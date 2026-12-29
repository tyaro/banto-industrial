//! 収集サービス（#383 段階2b / R1-C）: `banto-collect` の
//! [`Collector`] をこのアプリの設定 DB・データディレクトリに配線する
//! サービス層。
//!
//! chronogazer はこれまで収集エンジンを一切起動していなかった（`banto-collect`
//! は R1-A で依存に足しただけで使用箇所 0）。ここはその**最初の配線**にあたる。
//!
//! # ここまでの範囲（C-1 → C-2 → C-3a）
//!
//! C-1（#406）はサービス層の骨格（`start`/`stop`/`restart`/`state`/読み出し）
//! までで、**誰も [`CollectorService::start`] を呼んでいなかった**。
//!
//! C-2（#407）で足したのは**操作の口とその前提**だけ:
//!
//! * 起動時の自動開始（[`CollectorService::autostart`]）、
//! * ライフサイクル操作の**待ち時間の上限**（[`COLLECT_OPERATION_TIMEOUT`]）と、
//!   打ち切りを表す [`CollectOutcome::pending`]、
//! * そのために要る [`CollectorState::Starting`]。
//!
//! C-3a（この変更）で足したのは**読み出しの口**だけ:
//!
//! * 現在値（[`CollectorService::values`]）、接続状態
//!   （[`CollectorService::connections`]）、収集イベント一覧
//!   （[`CollectorService::events`]）の 3 つ、
//! * その 3 つが共有する**結末の型** [`Readout`] -「走っていない」「読めなかった」
//!   「読めて 0 件」を**別の値**にするためのもの、
//! * 現在値を**キューから外し**（[`CurrentValuesHandle`] を葉に公開）、
//!   キューを通る読み出しに**短い上限**（[`COLLECT_READ_TIMEOUT`]）を掛けた。
//!
//! 残りは変わらず別枠:
//!
//! * 画面（収集の状態表示・現在値表示・イベント一覧ページ）は **C-3b**、
//! * シミュレータハーネスと E2E は **C-4**（`tests/collect_roundtrip.rs` と
//!   `e2e/tests/user-simulator-roundtrip.spec.ts`）。
//!
//! # 扱う対象
//!
//! PLC 直結（SLMP / Modbus TCP）と OPC UA の接続（どれも broker のセッション）。
//! #383 段階3 で入れた Hub 経由の接続（`plc_connections.protocol = hub`、Hub の
//! REST・WebSocket の購読）は #1324 段 5 で消した - 下の「Hub 経由の接続の残り」。
//!
//! # PLC は broker のセッションを通して読む（R2b-3a-3）
//!
//! docs/hub/driver/banto-hub-driver-io-design.md §8（Q5）: SLMP / Modbus TCP の接続は、
//! 接続タスクが自分でソケットを張るのではなく、banto-hub と同じ
//! `banto-broker` のセッション（[`banto_collect::BrokerSessions`]）を通して読む。
//! 計画もドライバの `parse_address` で組む（`EngineConfig::drivers`）。保存時も
//! `banto-tags` の登録簿モードが同じドライバの規則を使う。
//!
//! * 開始で計画のどの接続にもセッションを用意し、停止で全部閉じる
//!   （[`Lifecycle::stop`]。止めた収集のために PLC と繋いだままにしない）。
//! * シミュレーションの接続は、セッションを用意する前にシミュレータを起動して
//!   設定の `host` / `port` を差し替える（`banto_collect::BrokerSimRegistry`、
//!   banto-hub と同じ部品）。シミュレーションの値は記録しない（今までどおり）。
//! * **出来事の時刻の変化**: `plc_disconnected` / `plc_reconnected` は banto-hub と
//!   同じ #344 の形になる - 読み取りが失敗した周期で `plc_disconnected`、broker が
//!   セッションを張り直した（broker の再接続の間隔、1 秒から 30 秒）後の最初の
//!   読み取りの成功で `plc_reconnected`（1 回の断に 1 組。二重には出さない）。
//!   読み取りと読み取りの間に収まる瞬断は、どの読み取りも見ていないので出来事に
//!   ならない。読み取りが見た瞬断は、セッションが
//!   `banto_collect::BROKER_RECONNECT_GRACE`（3 秒）以内に戻れば、収集の側は
//!   接続を待ち直すだけで自分の再試行の間隔を重ねない。理由の文言（`detail`、
//!   画面には出さない）は broker のもの。
//!
//! # 状態の表現 — 「収集対象 0 件」は異常ではない
//!
//! [`banto_collect::Collector::start`] は接続 0 件の構成を
//! [`CollectError::Config`] で拒否する。エンジンにとっては正しい（開く
//! スキーマが無い）が、**利用者にとってはエラーではなく「まだ何も登録して
//! いない」**。そこでこのサービスは `Collector::start` を呼ぶ**前に**
//! [`banto_collect::CollectorConfig::tag_count`] を見て、0 件なら
//! [`CollectorState::NoTargets`] という**専用の状態**を返す - #332 / #385 で
//! 確立した「**空とエラーを別の状態にする**」規律
//! （docs/implementation-checklist.md §5 の 1 行目）をここでも守る。
//!
//! **数えるのはタグ**であって、グループでも接続でもない。利用者にとっての
//! 「収集対象」は**タグ 1 本 1 本**で、グループと接続はその入れ物にすぎない
//! （入れ物だけ作って中身がまだ無い、は設定作業の途中として普通に起こる）。
//! [`banto_collect::build_config`] は**タグが 1 本も無い有効グループも計画に
//! 残す**ので、`group_count()` で数えると「有効な接続 1 件・有効なグループ
//! 1 件・**有効タグ 0 件**」という構成が素通りし、読む物が何も無いのに PLC へ
//! 繋ぎに行って tstore まで開いてしまう（#406 レビュー P2）。
//! `tag_count() == 0` は**グループ 0 件・接続 0 件の場合も必ず含む**（タグは
//! グループの中にしか居ない）ので、判定はこの 1 本で足りる - 「起こす条件」を
//! 2 本に割らない（docs/implementation-checklist.md §5）。
//!
//! 状態は 5 つだけ（[`CollectorState`]）: 停止中 / **起動中** / 動作中 /
//! 収集対象なし / 起動失敗（理由付き）。起動失敗の `reason` は
//! [`CollectError`] の文言をそのまま載せる（分類して捨てない）。
//!
//! # 開始時に不正な設定だけを外す（#414 段階2、2026-09-23 オーナー決定）
//!
//! 「開始時に不正なタグ・接続だけを外し、**残りを動かす**。不正なものが
//! あることは**必ず分かるようにする**」。以前は `banto_collect::build_config`
//! （厳格版。1 件でも不正なら全体が `CollectError::Config`）で組んでいたので、
//! 保存時の検証（#418）より前に入った不正なタグが 1 本あるだけで、正常な
//! 接続も含めて何も収集されなかった（docs/implementation-checklist.md §5
//! 「1 件の事故で全体を止めない」）。
//!
//! * 組み立ては `banto_collect::build_config_lenient_with_thresholds`（#532 で
//!   `build_config_lenient_from` から替えた。解釈器は同じで、しきい値だけを
//!   タグの列ではなく記録計の側の設定 `crate::tag_thresholds` から渡す）。不正な接続は
//!   配下のグループ・タグごと、不正なグループは配下のタグごと、不正なタグは
//!   その 1 本だけを外し、外した一覧（[`ExclusionView`]）を返す。
//!   **banto-hub が使う厳格版は変えていない**（厳格版は「緩い版の最初の除外で
//!   失敗する」形になり、文言は一字一句同じ）。
//! * 一覧は**状態の中に**持つ（[`CollectorState::Running`] /
//!   [`CollectorState::NoTargets`] の `exclusions`）。状態と一覧が食い違う
//!   組み合わせを型で作れなくするため - 停止・再起動で状態が変われば一覧も
//!   一緒に消える（前回の一覧が残らない）。公開用の [`CollectorStateView`]
//!   にもそのまま載せる（viewer に見せてよい理由は [`ExclusionView`] の doc）。
//! * **有効なタグが 1 本でも残れば `Running`**、全部外れたら `NoTargets`
//!   （`StartFailed` ではない - 失敗ではなく、動かすものが残らなかった）。
//! * 現在値（[`CollectorService::values`]）には、外したタグを `value: null`・
//!   品質 `invalid` で載せる（[`QualityView::Invalid`]。通信エラーの `bad` と
//!   区別する）。
//! * 外したタグには tstore の列を作らないので、その間のファイルを読むと
//!   **null**（`banto-tsquery` は「そのファイルのスキーマに無い `tag_key`」を
//!   欠測として返す）。`tests/exclusion_roundtrip.rs` が固定する。
//! * **収集イベントには記録しない**（2026-09-23 オーナー決定。
//!   `banto_collect::EventKind` は増やさない）。分かるようにするのは状態表示
//!   （`/settings/collect` の除外一覧）と `/tags` の印（[`registry_exclusions`]）
//!   だけ。
//!
//! # 内部の状態と、状態取得で公開する形を分ける
//!
//! [`CollectorState::StartFailed`] の `reason` は [`CollectError`] の文言
//! そのままなので、**接続先のホストや `data.dir` の絶対パスを含みうる**。
//! 一方で状態の**読み取り**は `viewer` にも開いている
//! （[`COLLECT_READ_ROLE`]）。その判断の根拠は「[`CollectorState`] には機微な
//! 情報が入っていない」ことだったのに、C-2 の実装は**内部の型をそのまま
//! ワイヤへ載せていた**（#407 レビュー P2-2）。
//!
//! そこで型を 2 つに分ける:
//!
//! * [`CollectorState`] は**内部・診断用**。`reason` を**持ったまま**変えない
//!   （分類して捨てない、という上の規律はそのまま）。
//! * [`CollectorStateView`] が**公開用**。`startFailed` という**状態そのものは
//!   返すが、理由は返さない**。
//!
//! **変換は [`CollectorStateView::from`] の 1 箇所だけ**で、REST
//! （`GET /api/collect`）も Tauri（`collect_status`）も
//! [`CollectorService::state_view`] を通る - [`COLLECT_AUDIT_RESOURCE`] や
//! 床の定数と同じ考え方で、**経路による食い違いを申し合わせではなく構造で
//! 防ぐ**。
//!
//! ## 理由はどこで利用者に伝わるか（公開から落とした分の埋め合わせ）
//!
//! **起動を実行した本人には、操作の戻り値が理由を伝える**。
//! [`CollectorService::start`]（`collect_start` / `POST /api/collect/start`）は
//! 起動に失敗したとき `Err` を返し、その中身は
//! [`CollectorState::StartFailed`] に焼き付けたのと**同じ文言**
//! （[`Lifecycle::fail_start`]）。押した人はその場でエラーとして理由を読める。
//!
//! **残る制約（黙って落とさないために明記する）**: 画面を再読み込みすると、
//! 状態取得は `startFailed` としか答えないので**理由は分からなくなる**。
//! 知りたければ「収集を開始」をもう一度押す（同じ構成ならまた同じ理由が
//! エラーとして返る）。**診断用の取得口（`admin` 限定で理由まで返す口）は
//! C-2 では作らない** - 作るなら床・監査・画面の置き場まで含めて別途決める。
//!
//! なお [`CollectOutcome::status`] は**内部の [`CollectorState`] のまま**で、
//! ここは意図的にそろえていない: [`CollectOutcome`] を受け取れるのは
//! `editor` 以上（[`COLLECT_OPERATION_ROLE`]）＝**操作を実行した本人**だけで、
//! その人には上のとおり理由が伝わってよい。公開用の型に落としているのは
//! **`viewer` にも開いている状態取得の経路**である。
//!
//! # 下位の失敗で上位の状態を書き換えない
//!
//! [`CollectorState`] が変わるのは **[`CollectorService`] 自身の
//! start/stop/restart のときだけ**。走り出した後の PLC 断・読み取り失敗・
//! append 失敗は `banto-collect` 側が `Bad` 品質フラグと `collect_events` の
//! イベントに変換して**回り続ける**設計なので（`banto-collect` の
//! `error.rs` / `task.rs` のモジュール doc）、それでこのサービスの状態を
//! 「停止」や「起動失敗」に落とすことはしない（#385 の規律 =
//! docs/implementation-checklist.md §5「状態を別軸に保つ」）。
//!
//! # ライフサイクルは専用タスクが所有する（ロックで守らない）
//!
//! [`Collector`] の**所有権そのもの**と、それに対応する状態遷移は
//! [`CollectorService`] ではなく**1 本の tokio タスク**（[`Lifecycle`]）が
//! 持つ。`start`/`stop`/`restart` と読み出しは、**コマンド（mpsc）+ 応答
//! （oneshot）**でそのタスクに依頼するだけで、呼び出し側は
//! [`Collector`] に指一本触れない。
//!
//! **なぜロックではなくタスクなのか（キャンセル安全性。#406 レビュー P2）**:
//! 以前はサービス側が `AsyncMutex<Option<Collector>>` を `take()` してから
//! `Collector::stop().await` していた。axum のハンドラは接続が切れれば
//! future を drop するので、**`take()` の後・`stop()` の完了前に呼び出し側が
//! 消える**ことが現実に起こる。そうなると `collector` は `None`・状態は
//! `Running` という食い違いが**そのまま残り**、しかも次の `stop()` は
//! 「走っていない」分岐に落ちて状態を直せない。さらに `Collector::stop()` は
//! **接続タスクの join と writer の最終 flush** なので、状態表示だけ直しても
//! 実体の停止は保証できない。ライフサイクル処理をタスク側に置けば、
//! **oneshot の受信側が落ちても送信が失敗するだけで、開始済みの処理は
//! 最後まで進む**（#400 で潰した「飛行中の操作」と同じ層の、キャンセル側）。
//!
//! この形から**ただで**出てくる保証:
//!
//! * タスクはコマンドを**逐次**処理するので、**新しい `start()` は前の
//!   `stop()` が完了するまで進まない**。二重起動の防止も「呼ばれた順に
//!   効く」も、ロックではなく**所有権と 1 本のキュー**が担保する。
//! * 接続状態の読み出し（[`CollectorService::connection_status`]）も**同じ
//!   タスク**へ依頼する（**キューは別**。下の「読み取りと操作でキューを
//!   分ける」）ので、**ライフサイクル操作の途中の [`Collector`] を覗くことが
//!   ない** - 返ってくるのは必ず「どれかの操作と操作の間」の姿で、状態と
//!   食い違わない。代償として、**起動処理の最中は読み出しがその完了まで
//!   待つ**ので、画面へ出す口（[`CollectorService::connections`]）には
//!   **短い上限** [`COLLECT_READ_TIMEOUT`] を掛けてある（下の「読み出しの
//!   3 つの口」）。
//! * コマンドを**送る前**に呼び出し側が消えた場合は、そもそも何も起きない
//!   （キューに積まれていないので、タスクは知らないまま）。
//!
//! **現在値だけはこのキューを通らない**（C-3a）。理由と代償は下の
//! 「現在値はキューから外して葉に公開する」。
//!
//! 残るロックは**公開ロック（葉）** [`CollectorContext::published`]
//! （`std::sync::Mutex`）**1 本だけ**で、**書くのはライフサイクルタスクだけ**。
//! `.await` をまたいで保持しないし、ここから他のロックを取らない。
//! ポーリング経路（[`CollectorService::state`] / [`CollectorService::values`]）は
//! **キューを通らない**ので、起動中（tstore を開いている最中）でも待たされない。
//!
//! **状態と現在値ハンドルを 1 本のロックに同居させている**のは、ロック順序の
//! 問題を**作らない**ため（docs/implementation-checklist.md §5「ロック順序を
//! 一方向に固定」）: 2 本に分けると「状態 → 現在値」「現在値 → 状態」の順序を
//! 決めて守らせる話になるが、1 本なら**そもそも 2 つ取る場面が無い**。
//! おまけに、書き込み口を [`CollectorContext::publish`] 1 本に絞れるので
//! **「状態は `Running` なのに現在値が取り下げられている」という食い違いが
//! 構造上作れない**（下の「現在値はキューから外して葉に公開する」）。
//!
//! # 起動時の自動開始と、「収集を再起動」だけが反映の口であること
//!
//! アプリ（`src-tauri` の `setup()`）と LAN サーバー単体（`banto-serve` の
//! `main()`）は、どちらも起動時に [`CollectorService::autostart`] を spawn
//! する（docs/archive/r1-plan.md の R1-C「起動時に build_config → start」）。
//! **失敗しても起動は止めない** - 理由は [`CollectorState::StartFailed`] に残るので画面から見える。
//! **収集対象 0 件は失敗ではない**（[`CollectorState::NoTargets`]）。
//!
//! **レジストリ（接続・グループ・タグ）の変更では自動再起動しない。** 反映は
//! **明示的な「収集を再起動」操作**（[`CollectorService::restart`]、
//! `collect_restart`）だけで行う。docs/archive/r1-plan.md の R1-C がそう定めている
//! のに加え、記録計としてはこちらが正しい: レジストリ CRUD のたびに
//! `restart()` を掛けると、**設定を 1 行直すたびに収集が途切れる**。タグの
//! 名前を 1 つ直す、しきい値を 1 つ足す、といった編集の最中に何度も
//! 収集が止まって立ち上がり直し、そのたびに tstore がローテーションして
//! ファイルが刻まれる。編集が一段落したところで利用者が 1 回押す方が、
//! 欠測も断片化も少ない。
//!
//! # 読み出しの 3 つの口 -「走っていない」「読めなかった」「0 件」を別にする
//!
//! C-3a の口は 3 つ: 現在値（[`CollectorService::values`]）、接続状態
//! （[`CollectorService::connections`]）、収集イベント一覧
//! （[`CollectorService::events`]）。**3 つとも [`Readout`] を返す**。
//!
//! [`Readout`] は「読めました」と「読めませんでした」を**同じ入れ物の別の値**に
//! する型で、これが C-3a の一番の勘所（docs/implementation-checklist.md §5
//! 「エラーを空に潰さない」/ #332 の 6 状態 / #400 の言い分け）:
//!
//! | 結末 | 意味 | 画面が言うべきこと |
//! | --- | --- | --- |
//! | [`Readout::NotRunning`] | 収集が走っていない（停止中 / `NoTargets` / 起動失敗） | 「収集は動いていません」 |
//! | [`Readout::Unavailable`] | 走ってはいるが**この 1 回が読めなかった**（[`COLLECT_READ_TIMEOUT`] で打ち切り / DB が読めない） | 「今は読めませんでした」（失敗とも 0 件とも言わない） |
//! | [`Readout::Ready`] | **読めた**。中身が空でも「0 件でした」という**事実** | 「0 件」 |
//!
//! 空の `HashMap` を返して「走っていない」を「0 件」に潰さない、というのは
//! C-1 から [`Option`] でやってきたこと（[`CollectorService::current_values`]）
//! の延長で、そこに**「読めなかった」という 3 つ目**を足したのが [`Readout`]。
//!
//! ## それぞれの口がどの結末を返しうるか（書いた分岐が到達すること）
//!
//! docs/implementation-checklist.md §5「書いた分岐が実際に到達するか確かめる」
//! に従って、**どの経路でどれが返るか**を明示しておく:
//!
//! * [`CollectorService::values`][] は `NotRunning`（葉に現在値ハンドルが
//!   無い）と `Ready`（0 件を含む）。**`Unavailable` は返らない** - 葉から
//!   読むので待つ相手がおらず、打ち切りようがない（それがキューから外した
//!   目的）。
//! * [`CollectorService::connections`][] は 3 つとも返る。`Unavailable` は
//!   「ライフサイクルタスクが遅い `start`/`stop` を処理している最中に
//!   [`COLLECT_READ_TIMEOUT`] が過ぎた」場合。
//! * [`CollectorService::events`][] は `Unavailable`（DB が読めない / 打ち
//!   切り）と `Ready`（0 件を含む）。**`NotRunning` は返らない** - 次項。
//!
//! ## イベント一覧だけ「走っていない」を返さない（意図的）
//!
//! `collect_events` は**過去の記録**であって、走っている収集エンジンの
//! 覗き窓ではない。収集が止まっていても「なぜ止まったか」を調べるために
//! 読むものなので、**停止中でも読めなければ意味が無い**
//! （docs/archive/r1-plan.md の R1-C が「`collect_events` のイベント一覧ページ
//! （banto 監査ログページの流儀）」と書いているとおり、`crate::audit` の
//! 一覧と同じ性質の口）。ここで「走っていないので返しません」と答えるのは、
//! **読めた過去を隠す**ことになる。
//!
//! したがって [`CollectorService::events`] は収集の状態を一切見ない。
//! 走っているかどうかを知りたい画面は [`CollectorService::state_view`] を
//! 併せて読むこと（状態はそちらが唯一の口、という C-2 からの線引きのまま）。
//!
//! ## 上限を [`COLLECT_OPERATION_TIMEOUT`] と別に持つ理由
//!
//! 読み出しは**ポーリングで引かれる口**なので、ライフサイクル操作の 30 秒は
//! 長すぎる（30 秒返らない口を 1 秒ごとに叩けば、飛行中の要求が積み上がる
//! だけ）。値と根拠は [`COLLECT_READ_TIMEOUT`] の doc。
//!
//! # 現在値はキューから外して葉に公開する（C-3a）
//!
//! 現在値は**この後ポーリングで引かれる**（R1-D の監視画面が 1 秒前後で
//! 回す）。C-2 までのようにライフサイクルタスクのコマンドキューを通すと、
//! **遅い `start()` の後ろで待たされる** - #400 で潰した「画面が固まる」型が
//! そのまま再発する。
//!
//! そこで [`CurrentValuesHandle`] は**葉に公開する**:
//!
//! * [`Collector::current_values`] は `Arc<RwLock<..>>` を包んだハンドルを
//!   `clone` して返すだけなので、**タスクの外に持ち出して保持してよい**
//!   （`banto_collect::current` のモジュール doc - 収集タスクが書き、表示層が
//!   読む前提の共有ハンドル）。
//! * ライフサイクルタスクは **start が成功したときに公開し、stop が完了した
//!   ときに取り下げる**。公開・取り下げは**状態と同じ 1 本のロック**
//!   （[`CollectorContext::publish`]）で行うので、
//!   **「`Running` なのにハンドルが無い」「`Stopped` なのにハンドルが残って
//!   いる」が構造上作れない**。
//! * 読む側（[`CollectorService::current_values`] /
//!   [`CollectorService::values`]）は**同期**で、キューもディスクも触らない。
//!
//! **接続状態は外に出せない**ので、こちらはキュー経由のまま:
//! [`Collector::status`] は `&Collector` を要求し、その中の `StatusMap` は
//! `banto-collect` 内で `pub(crate)`。`crates/` は変更しない方針なので、
//! ハンドルだけ葉へ持ち出すことができない。代わりに
//! [`COLLECT_READ_TIMEOUT`] を掛けて、**待たされ続ける代わりに「読めません
//! でした」と答える**（[`Readout::Unavailable`]）。
//!
//! # 読み取りと操作でキューを分ける（#408 レビュー P2-1）
//!
//! 上の [`COLLECT_READ_TIMEOUT`] は、**呼び出し側が待つのをやめる**だけの
//! ものだった。**投入済みの要求はキューに残り続ける**ので、C-3a の実装
//! （接続状態の読み取りを操作と同じキューへ送る）には次の経路があった:
//!
//! 1. 応答しない共有への `open` などで `start()` が長時間止まる、
//! 2. その間、画面が接続状態を 1 秒ごとにポーリングする。呼び出し側は
//!    2 秒で [`Readout::Unavailable`] を受け取って次の周回へ進むが、
//!    **要求はキューに積み上がる**、
//! 3. [`COMMAND_QUEUE_DEPTH`] 件が**既に呼び出し元へ答えを返した読み取り**で
//!    埋まる、
//! 4. その後の `stop()` / `restart()` が [`COLLECT_ENQUEUE_TIMEOUT`] に
//!    掛かり、「**混雑により未受付**」になる。
//!
//! つまり **`viewer` でもできる閲覧のポーリングが、`editor` の停止要求を
//! 受け付けさせなくする**。読み取りの**待ち時間**に上限を掛けても
//! **キュー内の要求数は減らない**ので、上限では直らない。
//!
//! そこで**チャネルを 2 本に分ける**:
//!
//! * 操作（[`Command`]）: [`COMMAND_QUEUE_DEPTH`] 件・`send_timeout`
//!   （[`COLLECT_ENQUEUE_TIMEOUT`]）・入らなければ未受付のエラー。**C-2 の
//!   ままで、何も変えていない。**
//! * 読み取り（[`ReadCommand`]）: [`READ_QUEUE_DEPTH`] 件と**小さく固定**し、
//!   **`try_send`**。枠が無ければ**待たずに即** [`Readout::Unavailable`]
//!   （「読めなかった」は [`Readout`] に既にある正しい表現。**新しい状態は
//!   増やさない**）。
//!
//! **枠が空くのは、ライフサイクルタスクがその要求を取り出したときだけ。**
//! 呼び出し側が [`COLLECT_READ_TIMEOUT`] で待つのをやめても枠は返さない -
//! 返す実装（打ち切りで permit を解放する等）にすると、**タスクが止まって
//! いる間に未処理の要求がいくらでも積み上がる**ので、分けた意味が無くなる
//! （オーナー指摘）。タスクが止まっている間に何件溜めても答えは返らないの
//! だから、**溜めないことが正しい**。
//!
//! ライフサイクルタスクは `tokio::select!` で 2 本を受け、`biased` で
//! **操作を優先**する。読み取りが後回しになっても「今は読めませんでした」で
//! 正しく畳めるが、操作にはその逃げ道が無い（停止は実行されなければ
//! ならない）。
//!
//! # タスクが居ないことを「走っていない」と答えない（#408 レビュー）
//!
//! [`Readout::NotRunning`] を返してよいのは「**状態を見て、走っていないと
//! 分かった**」ときだけ - [`Lifecycle`] タスクが実際に `collector` を見て
//! 「持っていない」と答えた場合である。**タスクが居なくなっていた**
//! （チャネルが閉じている / 応答の送信側が drop された = タスクが panic した）
//! ときは、C-3a では `None` に潰して `NotRunning` と答えていたが、これは
//! **二重に嘘になりうる**（オーナー判断）:
//!
//! 1. **[`CollectorService::state`] と食い違う。** 状態は**葉**
//!    （[`CollectorContext::published`]）から読むので、タスクが panic しても
//!    **最後に公開された状態（たとえば `running`）を返し続ける**。同じ画面に
//!    「状態: 動作中」と「接続状態: 走っていません」が並ぶことになる。
//! 2. **実際に収集が続いている公算が大きい。** `banto-collect` の
//!    [`Collector`] には **`Drop` 実装が無い**（`crates/banto-collect` 唯一の
//!    `impl Drop` はテスト用の `TempDir`）。タスクが panic して [`Collector`] が
//!    drop されても、`Collector::start` が spawn した**接続タスクは止まらない** -
//!    保持しているのは `JoinHandle`（drop は detach であって abort ではない）
//!    と停止合図の `watch::Sender<bool>` で、後者が drop されても値は `false`
//!    のままなので、受信側の停止条件（`*stop_rx.borrow()` が `true`）は成立
//!    しない。つまり「誰も収集していない」は事実とは限らない。
//!
//! **[`Readout::Unavailable`]（走ってはいるが、この 1 回が読めなかった）が
//! この状況を正しく言い表している。** 判定材料が無いときに「止まっている」側へ
//! 倒さない、というのは #387 の `KeyOutcome::Undetermined` で採った規律と同じ
//! （docs/implementation-checklist.md §5）。
//!
//! **読み出しの 3 つの口のうち、この分岐があるのは接続状態だけ**である:
//! 現在値（[`CollectorService::values`]）は葉を読むので判定が
//! [`CollectorContext::published`] そのもの（タスクの生死に左右されない）、
//! イベント一覧（[`CollectorService::events`]）はそもそも `NotRunning` を
//! 返さず、読めなければ既に [`Readout::Unavailable`]。
//!
//! `crates/` は**変更しない** - `Drop` が無いことは**事実として参照している
//! だけ**で、接続タスクを道連れにする設計にすべきかは `banto-collect` 側の
//! 別の判断（このアプリが先取りしない）。
//!
//! # 公開用の型 - 何を載せ、何を落としたか
//!
//! [`CollectorStateView`] と同じ考え方（#407 レビュー P2-2）で、**`banto-collect`
//! の内部型をそのままワイヤに載せない**。3 つの口の読み取りは
//! [`COLLECT_READ_ROLE`]（`viewer` 以上）に開いているので、**内部パス・接続先
//! ホスト・資格情報にあたるものを含めない**。
//!
//! | 公開型 | 載せるもの | 落としたもの |
//! | --- | --- | --- |
//! | [`CurrentSampleView`] | 値・`ptimeMs`・品質（`good`/`bad`/`stale`、#414 段階2 で外したタグの `invalid`）・`lastGoodMs`（#531） | 無し（`banto_collect::CurrentSample` の全部。機微なものが無い） |
//! | [`ExclusionView`]（#414 段階2、状態の `exclusions`） | 単位・行 id・キー・名前・理由の分類と文言 | 無し（元の `banto_collect::ConfigExclusion` にホスト・資格情報・パスが入っていない） |
//! | [`ConnectionView`]（[`ConnectionStatusView`] + `simulation`） | `connected` / `reconnecting`（`attempt`）/ `stopped`、走っている収集がその接続をシミュレータ相手に動かしているか（#413） | 無し（接続先ホスト・ポートはそもそもこの型に無い。`simulation` は真偽 1 つで、同じ値はレジストリの一覧でも viewer に読める） |
//! | [`CollectEventRow`] | `id`・`tsMs`・`kind`・`connectionKey`・`tagKey`・`level`・`value`・`limitValue`（#532） | **`detail`（自由文）** |
//!
//! 地図の鍵（`conn:<id>` / `tag:<id>`）は**そのまま載せる** - これは
//! レジストリの行 id であって接続先の情報ではなく、画面がタグ名・接続名と
//! 突き合わせるのに要る。
//!
//! **`collect_events.detail` を落とした理由**: あの列は自由文で、中身は
//! `banto-collect` が**外から受け取った文言をそのまま**入れている -
//! `plc_disconnected` は `banto_plc::PlcError` の文言（DNS 解決の失敗文など
//! **接続先が出うる**）、`append_failure_entered` は `banto_tstore` の
//! 書き込みエラー（**ファイルパスが出うる**）。C-2 の P2 で
//! [`CollectorState::StartFailed`] の `reason` を viewer に見せてしまったのと
//! **同じ類の漏れ**なので、ここは種類ごとに選り分けるのではなく
//! **列ごと SELECT しない**（[`CollectorService::events`] の SQL に `detail` が
//! 無い）。種類ごとの白名簿にすると、次に `detail` を足した誰かの分が黙って
//! 漏れる - 型と SQL で落としておけば、載せようとした時点で手が止まる。
//!
//! **残る制約（黙って落とさないために明記する）**: 画面は切断の理由や
//! 書き込み失敗の詳細を**見られない**。必要になったら、`banto-collect` 側で
//! 「利用者に見せてよい理由」を分類した項目を持たせる（自由文をフィルタする
//! のではなく、発生源で分ける）のが筋で、それは C-3a ではやらない。
//!
//! # 非有限の浮動小数点は公開する形で正規化する（#408 レビュー P2-2）
//!
//! `f64` は NaN・`+∞`・`-∞` を取りうるのに、**`serde_json` はそのどれも
//! `null` にする**（JSON に非有限の数が無いため）。[`CurrentSampleView`] が
//! [`banto_collect::CurrentSample`] の `value` と `quality` をそのまま写して
//! いた C-3a の実装では、`Some(f64::NAN)` + [`Quality::Good`] が
//!
//! ```json
//! {"value":null,"ptimeMs":42,"quality":"good"}
//! ```
//!
//! になる。**数値として使えないのに品質は good** なので、
//! recorder-requirements.md §3.2 が要求している「画面が Bad / Stale を
//! 出し分ける」が成立しない - 画面は品質を見て異常を判別できず、値が
//! 消えている理由も分からない。
//!
//! **実際の入力経路から到達する**: Modbus の浮動小数点デコードは非有限値を
//! 除外しておらず、`banto-collect` の `record_group()` も `Some(value)` /
//! `Quality::Good` のまま現在値キャッシュへ入れる。
//!
//! そこで**公開型への変換時に `is_finite()` を確かめ、非有限なら
//! `value: None` / `quality: bad` に正規化する**（[`CurrentSampleView`] の
//! [`From`]）。`number | null` と `good`/`bad`/`stale` という**現行の契約は
//! そのまま**で、語彙は増やさない。
//!
//! **なぜ変換の場所で直すのか**:
//!
//! * `crates/` は変更禁止（この PR の方針）なので、Modbus のデコード側や
//!   `banto-collect` のキャッシュ側では直せない。
//! * そもそも**内部のキャッシュには元の値が残ってよい** - 直したいのは
//!   「外に出す形が自己矛盾していること」であって、収集エンジンが何を
//!   受け取ったかではない。**公開する形だけを揃える**のは
//!   [`CollectorStateView`]（`reason` を落とす）や [`CollectEventRow`]
//!   （`detail` を落とす）と同じ層の仕事で、変換が 1 箇所
//!   （[`CurrentSampleView::from`]）しかないので**経路によって食い違わない**。
//! * デコード側の扱い（そもそも非有限値を読み取り失敗にするか）は別の判断で、
//!   直すならこの層ではなく発生源。ここで正規化しても**その判断を先取り
//!   しない**（公開する形が自己矛盾しないことだけを保証する）。
//!
//! # 無応答への上限 - 「打ち切り」は「失敗」ではない
//!
//! ライフサイクル操作は [`COLLECT_OPERATION_TIMEOUT`] で**待つのをやめる**。
//! 上限そのものの根拠はその定数の doc を参照。ここで押さえておくのは**言い
//! 分け**（#400 で確立したもの）:
//!
//! * 打ち切ったのは**待ち時間**であって**操作ではない**。ライフサイクルは
//!   専用タスクが所有しているので、**待つのをやめてもタスク側の処理は最後まで
//!   進む**。
//! * したがって [`CollectOutcome::pending`] が `true` のとき、呼び出し側は
//!   「失敗しました」と言ってはいけない。言うべきは「**まだ終わっていない**」。
//! * 「今どうなっているか」は [`CollectorService::state`] が**キューを通らずに**
//!   答えるので、打ち切った側もその後の画面も、そこを見れば追いつける。
//!
//! そのために [`CollectorState::Starting`] がある。上限で打ち切ったあと
//! `state()` が `Stopped` を返すと**嘘になる**（起動処理はタスク側で続いて
//! いる）ので、タスクは**tstore を開く前に**`Starting` を立て、成否が
//! 決まってから `Running` / `NoTargets` / `StartFailed` に遷移する。
//!
//! # 「受け付けた」とも言い切らない - 投入と完了待ちを分ける
//!
//! 上の言い分けには**裏返し**がある（#407 レビュー P2-1）。「失敗したと言い
//! 切らない」のと同じ厳密さで、「**受け付けたと言い切らない**」こと。
//!
//! [`CollectOutcome::pending`] は「**後から必ず実行される**」という約束で
//! あって、「混雑で投げられなかった」の言い換えではない。C-2 の初版は上限
//! 1 本を**キューへの投入待ちごと**包んでいたので、
//!
//! 1. 収集対象がある状態で起動処理が待機し、後続の操作でキュー（深さ
//!    [`COMMAND_QUEUE_DEPTH`]）が埋まる、
//! 2. `stop()` が満杯のキューに入れず `send().await` で待つ、
//! 3. 上限で打ち切り、呼び出し側には `pending: true` が返る、
//! 4. しかし**停止コマンドはどこにも送られていない**ので、起動処理が復帰しても
//!    停止は実行されず、**収集は動き続ける**、
//!
//! という経路で「受付済み」と嘘をついた。しかも REST / Tauri はこの戻り値を
//! `result: "ok"` / `pending: true` で監査に残すので、**応答も監査も受付済み
//! 扱い**になっていた。
//!
//! そこで上限を**2 本に分ける**（[`CollectorService::lifecycle`]）:
//!
//! * **投入**: [`COLLECT_ENQUEUE_TIMEOUT`] 付きの
//!   [`tokio::sync::mpsc::Sender::send_timeout`]。入らなかったら「**混雑により
//!   未受付**」という**エラー**を返す（`pending` ではない）。**実際に何も
//!   起きていない**のだから、ここは言い切ってよい。エラー経路なので
//!   REST / Tauri の記録も走らず、`result: "ok"` では残らない。
//! * **完了待ち**: 投入に**成功した後**だけ [`COLLECT_OPERATION_TIMEOUT`] を
//!   掛ける。ここで打ち切ったときだけ `pending: true`（＝タスクが必ず実行する）。
//!
//! **無期限待機には戻さない**（それは #400 で潰した「画面が永久に固まる」
//! そのものなので）。
//!
//! # 同じ DB を 2 つのプロセスで開かないこと（#392 A1 で防止、2026-10-10）
//!
//! デスクトップアプリと `banto-serve` は**どちらも**起動時に自動開始するので、
//! 両方が同じ設定 DB を開くと、2 つの収集エンジンが同じ時系列ファイル群へ
//! 書き込む（`banto-tstore` はプロセス間の排他を持たず、同じ時刻の行が 2 回
//! 入る、ローテーションが互いのファイルを踏む、といった壊れ方をする）。
//! これは [`crate::instance_lock`] が**DB を開く前**に取る単一インスタンス排他で
//! 防ぐ（2 つ目の起動は DB に触れずに終了する）。
//!
//! **残る範囲**: 排他の単位は DB ファイルなので、別の DB は同時に動かせる。ただし
//! **解決した `data.dir` が同じ**（相対でも絶対でも。例: 同じフォルダの
//! `a.sqlite3` と `b.sqlite3` が、既定の相対 `data.dir` をどちらも `<フォルダ>/data`
//! に解決する）と二重書き込みになり、防げない。DB ごとに専用のフォルダか
//! `data.dir` を割り当てること（`data.dir` への排他は今後の課題）。
//!
//! # 終了フックからの停止
//!
//! `src-tauri` の `shutdown_app_state` も**同じ口**（[`CollectorService::stop`]）
//! を通る。あちらは後始末全体に 5 秒の予算があり、超えたら待つのをやめるが、
//! **やめるのは待つ側だけで、タスク側の停止処理（join と最終 flush）は
//! そのまま続く**。プロセスがその直後に終わるので実害は無い - 途中で
//! 切り上げても、失われうるのは最後の未 flush 分だけ（固まる方が悪い）。
//!
//! # 終了の受付 - 開始の受付と終了の確定を直列にする（#392 A2 レビュー、2026-10-12）
//!
//! トレイの「終了」は、「収集していない」文言で同意を取ったら止めずに終了
//! する。その確認と終了の確定の間に別のタスク（REST・Tauri の
//! `collect_start`/`collect_restart`・起動時の自動開始）が開始を受け付けると、
//! **新しく始まった収集を再確認なしで止めて終了**してしまう。そこで、この
//! サービスが「終了受付中」の印と「受け付け済みでまだ終わっていない開始の
//! 数」を 1 本のロック（[`CollectorContext::admission`]）で持つ:
//!
//! * **開始の受付**（[`CollectorService::start`]・[`CollectorService::restart`]、
//!   自動開始も `start` を通る）は、キューへ投入する**前に**このロックの中で
//!   印を確かめ、立っていれば [`QUIT_IN_PROGRESS_MESSAGE`] の **`Err`** で断る
//!   （黙って捨てない。投入していないので「この操作は実行されていません」と
//!   言い切れる - [`ENQUEUE_BUSY_MESSAGE`] と同じ扱い）。立っていなければ
//!   受付数を 1 増やし、その札（`StartTicket`）を**コマンドに持たせて**
//!   投入する。札はタスクがその開始を処理し終えて**状態を公開した後**に
//!   落ち（受付数を 1 減らす）、投入に失敗したとき・タスクが居なくなって
//!   キューごと捨てられたときも `Drop` で必ず落ちる。
//! * **[`CollectorService::begin_quit_confirm`]** は同じロックの中で印を立て、
//!   「受付数が 1 以上か、状態が `Starting`/`Running`」を返す。
//!
//! **印は 2 種類**（#392 A2 再レビュー P2-2、2026-10-12）:
//!
//! * **確認のための一時的な印**（`Admission::confirm_hold`）。トレイの確認の
//!   答えが [`CollectorService::begin_quit_confirm`] で立て、確かめ直すとき
//!   （`AskAgain`）に [`CollectorService::cancel_quit_confirm`] で下ろす。
//! * **終了処理の取り消せない印**（`Admission::shutting_down`）。終了処理が
//!   [`CollectorService::begin_shutdown`] で立て、**誰も下ろさない**。
//!   `cancel_quit_confirm` はこちらに触れないので、OS のシャットダウンで後始末に
//!   入った後に遅れて届いたトレイの `AskAgain` が、終了処理の印を解除して
//!   開始を通してしまうことは無い（OS の経路は `QuitGate` を `Quitting` に
//!   しないので、トレイの答えが遅れて届きうる）。
//!
//! 受付はどちらかが立っていれば断る。
//!
//! 受付（印の確認と受付数の増加）と `begin_quit_confirm`（印を立てて受付数と状態を
//! 読む）が同じロックの下にあり、受付数が 0 に戻るのは状態の公開の後なので、
//! どちらが先でも「黙って止める」結果にならない: 開始が先なら `begin_quit_confirm` は
//! 「忙しい」（トレイは「収集中」の文言で確かめ直し、一時的な印を下ろす =
//! [`CollectorService::cancel_quit_confirm`]）、`begin_quit_confirm` が先なら開始が断られる。
//! キューの中で待っている開始（まだ `Starting` を公開していない）も受付数で
//! 数えるので見落とさない。印を立てるのに**キューを通らない**のは、トレイの
//! 答えのコールバックを、走っている開始（応答しない接続先へのダイヤルを
//! 含む）の後ろで待たせないため。停止（`stop`）は断らない。
//!
//! 取り消せない印は終了処理（`src-tauri` の `shutdown_app_state`・`banto-serve`
//! の終了）が先頭で立てる - OS のシャットダウンで `RunEvent::Exit` から
//! 後始末に入った場合も、後始末の途中で開始が受け付けられて、止めたはずの
//! 収集が閉じかけた DB の上で動き出すことは無い。
//!
//! **受付から投入までの隙間**（#392 A2 再レビュー P2-1）: 受付（札を取る）と
//! キューへの投入は別の区間なので、札を取った直後・投入の前に終了処理が
//! 取り消せない印を立て、終了の `stop` を先に投入・完了させることがありうる。
//! そのまま元の開始が投入されると、最後の停止の後に収集が立ち上がる（その
//! 収集の最終 flush は誰も行わない）。そこで**タスクが `Start`/`Restart` を
//! 処理する直前に、取り消せない印を確かめて断る**（同じ文言の `Err`）。
//! 終了処理は印を立ててから `stop` を投入し、タスクはキューを順に処理する
//! ので、終了の `stop` より後ろに並んだ開始は必ず印を見て断られる（前に
//! 並んだ開始はその `stop` が止める）。**終了の `stop` が終端の操作になる**。
//! 終了側が「未投入の札が 0 になるまで待つ」形を採らなかったのは、投入の
//! 待ち（`COLLECT_ENQUEUE_TIMEOUT`）が終了の予算（5 秒）と競合し、待つ側と
//! 待たれる側の順序を新たに決める必要が出るため - タスク側で断れば誰も
//! 待たない。一時的な印はタスク側では見ない（一時的な印より前に受け付けた
//! 開始は「忙しい」として数えられ、トレイが確かめ直すので、実行してよい）。
//!
//! # 保持期間（`retention.days`）について
//!
//! `crate::settings::StoreSettings` が `data.dir` / `retention.days` を持つ。
//! **このモジュールのコードはファイルを一切削除しない**（収集と削除は別の
//! 責務）。期限超過ファイルの自動削除（docs/chronogazer/recorder-requirements.md §3.4）は
//! [`banto_historian::retention`] が行う（#538。起動時と日付が変わるたびに
//! `banto_tstore::prune_files`）。`src-tauri` と `banto-serve` が、この
//! サービスと同じ `data.dir` を渡して起動する。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use banto_collect::{
    build_config_lenient_with_thresholds, config_exclusions, BrokerSessions, ClientFactory,
    CollectError, CollectEvent, Collector, CollectorOptions, ConfigExclusion, ConnectionStatus,
    CurrentReading, CurrentValuesHandle, EventSink, ExclusionUnit, GroupTiming, Quality,
    RegistrySnapshot, TimingHandle,
};
use banto_core::{BantoError, ListParams};
use banto_tags::{CollectionGroupService, PlcConnectionService, TagService};
use banto_tstore::{Clock, SystemClock};
// ロールの下限（`COLLECT_OPERATION_ROLE` / `COLLECT_READ_ROLE`）だけ、この
// service 層が名前を出す - 両経路の床を 1 か所で決めるため（transport の
// 知識ではなく「この資源を触ってよいのは誰か」という資源側の性質）。
use crate::users::Role;
use serde::Serialize;
use sqlx::SqlitePool;
use tokio::sync::{broadcast, mpsc, oneshot};

// banto v8（`crate::store_generation`）: DB を作り直して id を使い回す筋書きで、前の保存先の値が
// 読み出しに混ざらないことの試験。
#[cfg(test)]
mod store_generation_tests;

// R1-D の D-3a: 直近の履歴の読み出し（`GET /api/collect/history` /
// `collect_history`）。操作キューを通らない読み出しで、本体は子モジュール。
mod history;
mod state_intervals;
pub use history::{
    parse_tag_ids, validate_history_request, CollectHistory, HistoryGap, HistoryPoint,
    HistoryRequest, HistorySeries, HistoryUnitSpan, HISTORY_MAX_BINS, HISTORY_MAX_POINTS,
    HISTORY_MAX_TAGS, HISTORY_MAX_WINDOW_MS, HISTORY_READ_TIMEOUT,
};
pub use state_intervals::{StateInterval, StateIntervals, StateTotal};

// #1207 R3: 期間指定 CSV 出力のための読み出し（`GET /api/collect/export` /
// `collect_export`）。履歴の双子で、本体は子モジュール。
mod export;
pub use export::{
    validate_export_request, CollectExport, ExportMode, ExportRequest, ExportRow, ExportStat,
    ExportTag, EXPORT_MAX_ROWS, EXPORT_MAX_TAGS, EXPORT_MIN_INTERVAL_MS,
};

mod report_reads;
pub use report_reads::ReportReadError;

// #1306 ⑤a: 締めた日のトレンド・期間 CSV・日報が、保持の削除の口で tstore の SQLite を消した後も
// 同じ結果になる受入と、設計書 §8 の退避からの書き出し直しの試験。
#[cfg(test)]
mod archive_acceptance_tests;

/// 収集サービスの状態。**必要最小限の 5 つ**だけ（語彙を増やさない）。
///
/// * [`Self::Stopped`] - 止まっている（まだ一度も起動していない、または
///   停止した）。
/// * [`Self::Starting`] - **起動処理の最中**（構成の組み立てと tstore を
///   開く往復）。C-2 で足した - [`COLLECT_OPERATION_TIMEOUT`] で待つのを
///   やめたあと `Stopped` を返すと嘘になるため（このモジュールの doc
///   「無応答への上限」）。ここから必ず `Running` / `NoTargets` /
///   `StartFailed` のどれかへ抜ける。
/// * [`Self::Running`] - 走っている。`groups`/`tags` は**起動時に実際に
///   採用された**収集対象の数。
/// * [`Self::NoTargets`] - **有効なタグが 1 件も無い**ので起動しなかった
///   （有効な接続やグループだけがあってタグが空、も含む）。**エラーでは
///   ない**（このモジュールの doc 参照）。
/// * [`Self::StartFailed`] - 起動を試みて失敗した。`reason` は
///   [`CollectError`] の文言そのまま。
///
/// **これ以上増やさない。** 停止中を表す `Stopping` は足していない: 停止は
/// 短い（接続タスクは `biased` select で停止を最優先に見ており、`connect()`
/// は別タスク）ので、停止の最中に `Running` のままに見えるのは**安全側の
/// 嘘**（「まだ止まっていないかもしれない」と読める）で済む。`Starting` は
/// そうはいかない - `Stopped` のままだと「もう何も動いていない」という
/// **危険側の嘘**になるので、こちらだけ足した。
///
/// `Serialize` を導出しているのは、**操作の戻り値**
/// （[`CollectOutcome::status`]）がこの型のままワイヤに載るため - 判別共用体の
/// まま画面へ渡す（`{"state":"running","groups":2,"tags":10}`）。
///
/// **状態の取得（`viewer` にも開いている経路）はこの型を載せない。**
/// `reason` を落とした [`CollectorStateView`] を通す - 理由はこのモジュールの
/// doc「内部の状態と、状態取得で公開する形を分ける」。
///
/// **#414 段階2: `Running` と `NoTargets` は、その起動で外した設定の一覧
/// （`exclusions`）を持つ**（このモジュールの doc「開始時に不正な設定だけを
/// 外す」）。状態の**中**に持たせているのは、状態と一覧が食い違う組み合わせ
/// （「停止中なのに前回の除外一覧が残っている」「再起動したのに古い一覧」）を
/// **型で作れなくする**ため - 別のフィールドに置くと、状態だけ書き換えて一覧を
/// 書き忘れるコードが書けてしまう。停止・起動中・起動失敗には一覧が無い
/// （その時点で走っている構成が無い）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum CollectorState {
    Stopped,
    Starting,
    Running {
        groups: usize,
        tags: usize,
        /// 走っている収集が**実際に読んでいる**タグのキー（`tag:<id>`、
        /// `GET /api/collect/values` のキーと同じ綴り、昇順）。#1198: 現在値の
        /// キャッシュは最初の値が書かれたタグしか持たないので、キーが無いことは
        /// 「保存済み・未反映」とも「反映済みだが未受信」とも取れる。開始で採用した
        /// 設定（`build_config_lenient_*` の戻り）から取るので、除外で外れた
        /// タグは入らない（`exclusions` 側にある）。レジストリの今の値ではない。
        /// 件数は `tags` と同じ（`tag_keys.len() == tags`）。ChronoGazer は
        /// 実行中に設定を差し替えない（再起動で入れ替える）ので、更新の経路は
        /// 開始だけ。
        #[serde(rename = "tagKeys")]
        tag_keys: Vec<String>,
        exclusions: Vec<ExclusionView>,
    },
    NoTargets {
        exclusions: Vec<ExclusionView>,
    },
    StartFailed {
        reason: String,
    },
}

/// [`CollectorState`] の**公開用**の形（#407 レビュー P2-2）。
///
/// [`CollectorState`] と**同じ 5 つの状態**を、**同じ綴り**
/// （`#[serde(tag = "state", rename_all = "camelCase")]` なので
/// `stopped`/`starting`/`running`/`noTargets`/`startFailed`。
/// [`CollectorState::as_str`] や監査の `collectState` とも一致する）で表す。
/// 違いは 1 つだけ - **[`Self::StartFailed`] に `reason` が無い**。
///
/// **なぜ型ごと分けるのか**: [`CollectorState::StartFailed`] の `reason` は
/// [`CollectError`] の文言そのままで、接続先のホストや `data.dir` の絶対パスを
/// 含みうる。状態の読み取りは `viewer` にも開いている
/// （[`COLLECT_READ_ROLE`]）ので、**内部の型をそのままワイヤへ載せると、
/// 「状態に機微な情報を含めない」という床を下げた前提が実装で満たされない**。
/// `#[serde(skip)]` を `reason` に付けて 1 つの型で済ます手もあるが、それだと
/// **診断（理由を見たい）と公開（見せたくない）が同じ型の同じフィールドに
/// 同居し続ける**ので、次に誰かが `reason` を使う口を足したときに黙って漏れる。
/// 型が違えば、公開経路に内部の型を載せようとした時点でコンパイルが止まる。
///
/// **変換は [`From`] の 1 実装だけ**。REST も Tauri も
/// [`CollectorService::state_view`] を通るので、経路によって公開する情報が
/// 割れようがない（[`COLLECT_AUDIT_RESOURCE`] と同じ作法）。
///
/// 起動に失敗した理由が**どこで利用者に伝わるか**（と、画面を再読み込み
/// すると分からなくなるという残る制約）は、このモジュールの doc
/// 「理由はどこで利用者に伝わるか」を参照。
///
/// **#414 段階2: 除外の一覧（`exclusions`）は載せる**。中身は
/// [`ExclusionView`] で、viewer に見せてよいもの（単位・キー・名前・理由の
/// 分類と文言）だけ - 根拠は [`ExclusionView`] の doc。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum CollectorStateView {
    Stopped,
    Starting,
    Running {
        groups: usize,
        tags: usize,
        /// 走っている収集が**実際に読んでいる**タグのキー（`tag:<id>`、
        /// `GET /api/collect/values` のキーと同じ綴り、昇順）。#1198: 現在値の
        /// キャッシュは最初の値が書かれたタグしか持たないので、キーが無いことは
        /// 「保存済み・未反映」とも「反映済みだが未受信」とも取れる。開始で採用した
        /// 設定（`build_config_lenient_*` の戻り）から取るので、除外で外れた
        /// タグは入らない（`exclusions` 側にある）。レジストリの今の値ではない。
        /// 件数は `tags` と同じ（`tag_keys.len() == tags`）。ChronoGazer は
        /// 実行中に設定を差し替えない（再起動で入れ替える）ので、更新の経路は
        /// 開始だけ。
        #[serde(rename = "tagKeys")]
        tag_keys: Vec<String>,
        exclusions: Vec<ExclusionView>,
    },
    NoTargets {
        exclusions: Vec<ExclusionView>,
    },
    /// 起動を試みて失敗した。**理由は載せない**（上の doc 参照）。
    StartFailed,
}

impl From<&CollectorState> for CollectorStateView {
    fn from(state: &CollectorState) -> Self {
        match state {
            CollectorState::Stopped => Self::Stopped,
            CollectorState::Starting => Self::Starting,
            CollectorState::Running {
                groups,
                tags,
                tag_keys,
                exclusions,
            } => Self::Running {
                groups: *groups,
                tags: *tags,
                tag_keys: tag_keys.clone(),
                exclusions: exclusions.clone(),
            },
            CollectorState::NoTargets { exclusions } => Self::NoTargets {
                exclusions: exclusions.clone(),
            },
            // **ここが全部**: 理由を落とすのはこの 1 行だけ。
            CollectorState::StartFailed { .. } => Self::StartFailed,
        }
    }
}

/// 除外の単位（#414 段階2）。ワイヤの綴りは `connection` / `group` / `tag`
/// （`banto_collect::ExclusionUnit::as_str` と同じ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum ExclusionUnitView {
    Connection,
    Group,
    Tag,
}

impl From<ExclusionUnit> for ExclusionUnitView {
    fn from(unit: ExclusionUnit) -> Self {
        match unit {
            ExclusionUnit::Connection => Self::Connection,
            ExclusionUnit::Group => Self::Group,
            ExclusionUnit::Tag => Self::Tag,
        }
    }
}

/// 開始時に外した設定 1 件の**公開用の形**（#414 段階2、
/// `banto_collect::ConfigExclusion` から作る）。
///
/// JSON は `{"unit":"tag","id":7,"key":"tag:7","name":"温度",
/// "reason":"invalidAddress","message":"このドライバのアドレスとして…"}`。
///
/// **viewer に見せてよいか（確かめた範囲）**: 載せるのはレジストリの行 id・
/// キー（`conn:<id>` 等。現在値・接続状態の地図と同じ鍵）・行の名前・理由の
/// 分類（固定の綴り）・理由の文言。文言に入りうるのは、その行が持つ値
/// （プロトコル名・ポート番号・ユニット ID・収集周期・アドレス・データ型）、
/// `banto_plc` のアドレス解析エラー文（アドレス文字列について述べるだけ）、
/// 親の接続・グループの名前 - どれも `GET /api/plc-connections` /
/// `/api/collection-groups` / `/api/tags`（viewer 以上）で既に読める。
/// **接続先ホスト・資格情報（`database`/`username`/`password`）・ファイル
/// パスは、元の `ConfigExclusion` にそもそも入っていない**（ホスト名は理由の
/// どの分類にも使っていない）。実際の JSON はテスト
/// `exclusion_view_json_carries_only_registry_facts` が固定する。
///
/// 起動失敗の `reason`（[`CollectError`] の文言）とは**別物**: あちらは
/// DB やファイルパスを含みうる自由文で、ここは発生源（`banto-collect`）で
/// 分類した理由から作った文言だけを載せる（モジュール doc「公開用の型」の
/// 「発生源で分ける」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct ExclusionView {
    pub unit: ExclusionUnitView,
    /// レジストリの行 id（`unit` に応じて接続・グループ・タグの id）。
    pub id: i64,
    /// `conn:<id>` / `grp:<id>` / `tag:<id>`。
    pub key: String,
    pub name: String,
    /// 機械可読な分類（`banto_collect::ExclusionReason::code`）。
    pub reason: &'static str,
    /// 人間向けの文言（`banto_collect::ExclusionReason::message`。タグは
    /// #418 の保存時の拒否理由と同じ文言）。
    pub message: String,
}

impl From<&ConfigExclusion> for ExclusionView {
    fn from(exclusion: &ConfigExclusion) -> Self {
        Self {
            unit: exclusion.unit.into(),
            id: exclusion.id,
            key: exclusion.key.clone(),
            name: exclusion.name.clone(),
            reason: exclusion.reason.code(),
            message: exclusion.reason.message(),
        }
    }
}

fn exclusion_views(exclusions: &[ConfigExclusion]) -> Vec<ExclusionView> {
    exclusions.iter().map(ExclusionView::from).collect()
}

/// **今のレジストリで収集を開始したら外される設定**（#414 段階2、`/tags` の
/// 印）。REST（`GET /api/config-exclusions`）と Tauri
/// （`config_exclusions_list`）の両方がこれを呼ぶ。
///
/// 判定は `banto_collect::config_exclusions` - **収集の開始
/// （[`Lifecycle::start`]）が使う `build_config_lenient_from` そのもの**で、
/// 画面（TS）には書き写さない（`collect_events` と同じ流儀）。
/// 走っている収集の状態ではなく**レジストリの今の値**で判定する（収集が
/// 止まっていても、編集中に分かるように）。走っている収集が実際に何を外して
/// いるかは [`CollectorStateView`] の `exclusions`。
///
/// 3 つの一覧は別々の読み取りで、同じトランザクションではない
/// （`RegistrySnapshot::load` と同じ）。間に編集が
/// 挟まっても、画面は編集のたびに取り直す（`/tags` の再取得）ので次で
/// 追いつく。
pub async fn registry_exclusions(
    plc_connections: &PlcConnectionService,
    collection_groups: &CollectionGroupService,
    tags: &TagService,
    drivers: &banto_driver_api::DriverRegistry,
) -> Result<Vec<ExclusionView>, BantoError> {
    let snapshot = RegistrySnapshot {
        connections: plc_connections.list(ListParams::default()).await?.rows,
        groups: collection_groups.list(ListParams::default()).await?.rows,
        tags: tags.list(ListParams::default()).await?.rows,
        // The exclusions never read secrets (ChronoGazer's rows have none, design §6.7).
        secrets: Vec::new(),
    };
    Ok(exclusion_views(&config_exclusions(&snapshot, drivers)))
}

impl CollectorState {
    /// 走っているか。`state()` の呼び出し側が毎回 `matches!` を書かずに
    /// 済むだけの薄い述語。
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running { .. })
    }

    /// 止めるべき収集があるか（走っている・開始中）。終了の確認の文言と
    /// [`CollectorService::begin_quit_confirm`] の「忙しいか」の判定に使う（#392 A2）。
    /// 開始中も含める（開始処理は止めないと走り切ってしまう）。対象 0 件・
    /// 開始失敗・停止中はエンジンが無いので含めない。
    pub fn is_collecting(&self) -> bool {
        matches!(self, Self::Running { .. } | Self::Starting)
    }

    /// 監査ログ用の短い識別子。**`serde` が付けるタグと同じ綴り**（上の
    /// `#[serde(tag = "state", rename_all = "camelCase")]`）なので、監査で
    /// 見た値と画面で見た値が一致する。
    ///
    /// **理由（`StartFailed` の `reason`）も件数も載せない** - 監査の detail に
    /// 入れてよいのは「操作者」と「結果の状態」までで、接続先・ファイルパス
    /// といった内部の詳細を持ち込まないため（`reason` は [`CollectError`] の
    /// 文言そのままで、ホストやパスを含みうる）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running { .. } => "running",
            Self::NoTargets { .. } => "noTargets",
            Self::StartFailed { .. } => "startFailed",
        }
    }
}

/// 監査ログ（`crate::audit`）で収集の操作に付ける `resource`。
///
/// **拒否も成功も、REST も Tauri も、必ずこの 1 つの値**。定数にして両方の
/// 経路から参照させているのは、#397 の P2-D で踏んだ穴を繰り返さないため:
/// あのときは Hub の拒否が REST 側 `"hub"` / Tauri 側 `"settings"` に割れて
/// いて、「hub への拒否だけ抽出する」フィルタが Tauri 分を黙って取りこぼして
/// いた。**同じ操作が経路によって別の `resource` にならない**ことを、
/// 申し合わせではなく 1 つの定数で担保する。
///
/// `action` の側は操作ごとに違う（`start` / `stop` / `restart`、拒否は
/// ガードが書く `denied`）ので、既存の語彙（`create`/`delete`/… と同じ
/// 「小文字の動詞」）に合わせて各呼び出し側が書く。
pub const COLLECT_AUDIT_RESOURCE: &str = "collect";

/// 収集の**変更操作**（開始・停止・再起動）に要る最低ロール。
///
/// **`editor` 以上**（`admin` ではない）: docs/chronogazer/recorder-requirements.md §3.6
/// 「収集の開始/停止は editor 以上」と、そこに追記された 2026-09-18 の
/// オーナー決定 -「banto-hub は同種の制御を admin 限定にしているが、
/// chronogazer は別プロダクトであり R0 本文の決定を継承する。**banto-hub の
/// 先例に引きずられて admin 限定へ変更しない**」。
///
/// [`COLLECT_AUDIT_RESOURCE`] と同じく**両経路がこの 1 つの定数を参照する** -
/// REST（`crate::rest` の `collect_router` が変更ルートに掛ける
/// `RoleGuard`）と Tauri（`src-tauri` の `require_collect_editor`）で床が
/// 割れようがないようにするため。
pub const COLLECT_OPERATION_ROLE: Role = Role::Editor;

/// 収集の**状態の読み取り**に要る最低ロール。
///
/// **`viewer` 以上**（2026-09-20 オーナー決定、#407 レビュー）。R0 §3.6 の
/// viewer は「**閲覧のみ**」であって「何も見えない」ではない。収集が動いて
/// いるかどうかは**監視画面（C-3 / R1-D）の基本情報**であり、この床で公開
/// するのは [`CollectorStateView`] - 「止まっている / 起動中 / 走っている
/// （件数）/ 対象なし / 起動失敗」しか語らず、接続先もキーもファイルパスも
/// 出ない。viewer に見せて困るものが無い。
///
/// **その前提は型で担保する**（#407 レビュー P2-2）。内部の
/// [`CollectorState::StartFailed`] は `reason` を持っており、そこには
/// [`CollectError`] の文言（ホストや絶対パスを含みうる）がそのまま載る。
/// 床をここまで下げてよい理由が「状態に機微な情報が無いこと」である以上、
/// **公開経路には内部の型を載せない** - 必ず
/// [`CollectorService::state_view`] を通す。
///
/// 接続先やキーの情報を扱う口が `admin` 限定なのとは違い、**収集の稼働状態は
/// それとは性質が違う** - 先例に引きずられない、という 2026-09-18 の決定と同じ
/// 考え方をここでも採る。
///
/// **床は分けても [`COLLECT_AUDIT_RESOURCE`] は分けない**: 読み取りの拒否も
/// 変更の拒否も、同じ `"collect"` で記録する。
pub const COLLECT_READ_ROLE: Role = Role::Viewer;

/// ライフサイクル操作（`start`/`stop`/`restart`）1 回の結末。
///
/// **`pending` は「失敗」ではない。** `true` は「[`COLLECT_OPERATION_TIMEOUT`]
/// まで待ったが、まだ終わっていない」という意味で、打ち切ったのは**待ち時間**
/// だけ - ライフサイクルタスク側の処理はそのまま最後まで進む（このモジュールの
/// doc「無応答への上限」/ #400 で確立した言い分け）。呼び出し側は
/// 「失敗しました」ではなく「**まだ終わっていません**」と言い、続きは
/// [`CollectorService::state`] で追うこと。
///
/// **裏返しも同じだけ厳密に**（#407 レビュー P2-1）: `pending` が返るのは
/// **依頼がライフサイクルタスクのキューに確かに入った後**だけ。混雑で入れられ
/// なかったときは「受け付けた」と言わず、**エラー**を返す（このモジュールの
/// doc「「受け付けた」とも言い切らない」/ [`COLLECT_ENQUEUE_TIMEOUT`]）。
/// `pending: true` は「**後から必ず実行される**」という約束である。
///
/// `status` は**打ち切った時点**の状態なので、`pending == true` のときはほぼ
/// [`CollectorState::Starting`]（あるいは、停止の最中なら直前の状態）になる。
///
/// `status` が**公開用の [`CollectorStateView`] ではなく内部の
/// [`CollectorState`]** なのは意図的 - これを受け取れるのは
/// [`COLLECT_OPERATION_ROLE`]（`editor` 以上）＝**操作を実行した本人**だけで、
/// その人には起動失敗の理由が伝わってよいため（モジュール doc
/// 「理由はどこで利用者に伝わるか」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CollectOutcome {
    pub status: CollectorState,
    pub pending: bool,
}

impl CollectOutcome {
    /// 操作が終わった。
    fn settled(status: CollectorState) -> Self {
        Self {
            status,
            pending: false,
        }
    }

    /// 上限まで待ったが、まだ終わっていない。
    fn still_working(status: CollectorState) -> Self {
        Self {
            status,
            pending: true,
        }
    }
}

// --- C-3a: 読み出しの結末と、その公開用の形 ---------------------------------

/// 読み出し 1 回の結末。**3 つの口（現在値・接続状態・イベント一覧）が
/// 共有する**（このモジュールの doc「読み出しの 3 つの口」）。
///
/// 「**走っていない**」「**読めなかった**」「**読めて 0 件**」を
/// **別の値**にするためだけの型で、これが C-3a の一番の勘所
/// （docs/implementation-checklist.md §5「エラーを空に潰さない」）。空の
/// コレクションを返して 3 つを 1 つに潰すと、画面は「0 件です」としか言えず、
/// 利用者は**収集が止まっているのか・読めなかったのか・本当に何も無いのか**を
/// 区別できない。
///
/// ワイヤ形は判別共用体（`{"state":"ready","data":…}` /
/// `{"state":"notRunning"}` / `{"state":"unavailable"}`）で、
/// [`CollectorStateView`] と同じ作法（このアプリの流儀）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum Readout<T> {
    /// 収集が走っていない（停止中 / [`CollectorState::NoTargets`] /
    /// [`CollectorState::StartFailed`]）。**0 件ではない。**
    ///
    /// **これを返してよいのは「状態を見て、走っていないと分かった」とき
    /// だけ**（#408 レビュー）。読み取りの仕組みが壊れていて**判定できな
    /// かった**ときは [`Self::Unavailable`] - 「分からない」を「止まって
    /// いる」側へ倒さない（このモジュールの doc「タスクが居ないことを
    /// 「走っていない」と答えない」）。
    NotRunning,
    /// 走ってはいるが、**この 1 回が読めなかった** -
    /// [`COLLECT_READ_TIMEOUT`] で打ち切った、または DB が読めなかった。
    ///
    /// **「失敗しました」とも「0 件です」とも言わないこと**（#400 で確立した
    /// 言い分けと同じ）。次のポーリングで読めるかもしれない。
    Unavailable,
    /// **読めた**。`data` が空でも、それは「0 件でした」という**事実**。
    Ready { data: T },
}

impl<T> Readout<T> {
    /// 監査・ログ・テスト用の短い識別子。**`serde` が付けるタグと同じ綴り**
    /// （[`CollectorState::as_str`] と同じ役割）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotRunning => "notRunning",
            Self::Unavailable => "unavailable",
            Self::Ready { .. } => "ready",
        }
    }

    /// 読めたときだけ中身を借りる。**`None` が「0 件」を意味しない**ことに
    /// 注意（0 件は `Some` の中の空）。
    pub fn data(&self) -> Option<&T> {
        match self {
            Self::Ready { data } => Some(data),
            _ => None,
        }
    }
}

/// [`banto_collect::Quality`] の公開用の形（`good` / `bad` / `stale`）。
///
/// 内部型が `Serialize` を導出していないので、**ワイヤの綴りをこちらで
/// 決める**（画面が Stale / Bad を出し分けられること自体が
/// recorder-requirements.md §3.2 の要求）。`Stale` は保存されず
/// **読み取り時に導出される**品質で、
/// [`banto_collect::CurrentValuesHandle::snapshot`] が既に導出済みの値を
/// くれる - ここでは詰め替えるだけ。
///
/// **`invalid` はこの公開型にだけある**（#414 段階2、2026-09-23 オーナー
/// 決定）: 開始時に**設定が不正で外した**タグ（アドレスが読めない、所属する
/// 接続・グループが外れた）。`banto_collect::Quality` には無い - 収集エンジン
/// はそのタグを最初から読んでいないので、品質を付ける相手がいない。
/// **通信エラーの `bad` と区別する**: `bad` は「読みに行って失敗した」
/// （待てば直りうる）、`invalid` は「設定を直して収集を再起動するまで
/// 読まない」。値は常に `null`（[`CurrentSampleView::invalid`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum QualityView {
    Good,
    Bad,
    Stale,
    Invalid,
}

impl From<Quality> for QualityView {
    fn from(quality: Quality) -> Self {
        match quality {
            Quality::Good => Self::Good,
            Quality::Bad => Self::Bad,
            Quality::Stale => Self::Stale,
        }
    }
}

/// [`banto_collect::CurrentSample`] の公開用の形。
///
/// **品質と時刻を必ず載せる**: 値だけ返すと、画面は「通信エラーで古い値を
/// 表示し続けている」のか「今読めた値」なのかを言えない
/// （recorder-requirements.md §3.2 の Stale / Bad 表示）。落としたものは
/// **無い** - `CurrentSample` は値・時刻・品質しか持たず（#531 で最後に使える
/// 値を受け取った時刻 `last_good_ms` を足した）、機微なものが無い
/// （このモジュールの doc「公開用の型」）。
///
/// **非有限の値（NaN・±∞）はここで正規化する** - このモジュールの doc
/// 「非有限の浮動小数点は公開する形で正規化する」（#408 レビュー P2-2）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CurrentSampleView {
    /// スケーリング済みの値。**読めなかったサンプルは `None`**（`quality` が
    /// `bad`）- ここを 0 に潰さない。
    ///
    /// **常に有限**（`is_finite()`）。非有限の値は [`From`] で `None` +
    /// `bad` に正規化されるので、`null` と `good` が同居することはない。
    pub value: Option<f64>,
    /// このサンプルの時刻（UTC epoch ミリ秒、収集 PC の時計）。**読みに行った
    /// 時刻**で、`bad` でも失敗した読み取りの時刻が入る（切断中は毎周期
    /// 進む）。「最後に値を受け取った時刻」は [`Self::last_good_ms`]。
    ///
    /// **`invalid` のときだけ `None`**（#414 段階2）: 外したタグは一度も
    /// 読んでいないので、サンプルの時刻が無い。それ以外の品質では必ず
    /// `Some`（収集エンジンのキャッシュの時刻そのまま）。
    pub ptime_ms: Option<i64>,
    pub quality: QualityView,
    /// **最後に使える値を受け取った時刻**（UTC epoch ミリ秒。#531 レビュー）:
    /// 品質 good・有限値のサンプルでだけ進み、`bad` の間は止まる
    /// （`banto_collect::CurrentReading::last_good_ms`）。`None` = 収集を
    /// 開始してから一度も受け取っていない（`invalid` も `None`）。画面の
    /// 「最後に受け取った値」はこれだけを使う（`ptimeMs` を使うと、切断中も
    /// 時刻が進み、一度も読めていないタグも何か受け取ったように見える）。
    pub last_good_ms: Option<i64>,
}

impl CurrentSampleView {
    /// 開始時に外したタグの現在値（#414 段階2）: 値も時刻も無く、品質は
    /// [`QualityView::Invalid`]。
    pub fn invalid() -> Self {
        Self {
            value: None,
            ptime_ms: None,
            quality: QualityView::Invalid,
            last_good_ms: None,
        }
    }
}

impl From<&CurrentReading> for CurrentSampleView {
    /// **非有限の値をここで畳む**（#408 レビュー P2-2。理由はこのモジュールの
    /// doc「非有限の浮動小数点は公開する形で正規化する」）。
    ///
    /// `ptime_ms` は**そのまま**残す - 「いつのサンプルか」は値が使えなくても
    /// 正しい情報で、`Quality::Bad` の既存のサンプル（`value: None`）でも
    /// 同じように載せている。
    fn from(reading: &CurrentReading) -> Self {
        let sample = &reading.sample;
        let last_good_ms = reading.last_good_ms;
        match sample.value {
            // NaN・+∞・-∞: `serde_json` はこれを `null` にするので、
            // そのまま写すと「**値が無いのに品質は good**」になり、画面が
            // 品質を見て異常を判別できなくなる。**数値として使えない**の
            // だから、`value` を落とすのと同時に品質も `bad` にする。
            Some(value) if !value.is_finite() => Self {
                value: None,
                ptime_ms: Some(sample.ptime_ms),
                quality: QualityView::Bad,
                last_good_ms,
            },
            _ => Self {
                value: sample.value,
                ptime_ms: Some(sample.ptime_ms),
                quality: sample.quality.into(),
                last_good_ms,
            },
        }
    }
}

/// [`banto_collect::ConnectionStatus`] の公開用の形
/// （`{"status":"connected"}` / `{"status":"reconnecting","attempt":2}` /
/// `{"status":"stopped"}`）。
///
/// 落としたものは**無い**: この型は接続先のホストもポートも資格情報も
/// 持っていない（持っているのは状態と再接続の試行回数だけ）。`attempt` は
/// 残す - 「切れてから何回目か」はヘルス表示の実用情報で、機微ではない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub enum ConnectionStatusView {
    Connected,
    Reconnecting { attempt: u32 },
    Stopped,
}

impl From<&ConnectionStatus> for ConnectionStatusView {
    fn from(status: &ConnectionStatus) -> Self {
        match status {
            ConnectionStatus::Connected => Self::Connected,
            ConnectionStatus::Reconnecting { attempt } => Self::Reconnecting { attempt: *attempt },
            ConnectionStatus::Stopped => Self::Stopped,
        }
    }
}

/// 接続ごとの状態の公開用の形（#413）: [`ConnectionStatusView`] に
/// **「この接続が今シミュレータ相手に走っているか」**を添えたもの。
/// JSON は `{"status":"connected","simulation":true}` のように平たく並ぶ
/// （`status` の綴りと `attempt` は #408 のまま - 既存の読み手は壊れない）。
///
/// **`simulation` はレジストリの今の値ではなく、走っている収集が起動時に
/// 使った値**（[`Lifecycle`] が起動のたびに控える）。レジストリの変更では
/// 自動再起動しない（C-2 の決定）ので、切替を保存しただけの接続は
/// 「収集を再起動」まで前の姿で走っている - 画面が「シミュレーション中
/// （値は記録されません）」と出すのを、**実際にそうなっているとき**だけに
/// するため。
///
/// **viewer に見せてよいか**: 真偽 1 つで、接続先・資格情報・パスを含まない。
/// しかも同じ真偽は `GET /api/plc-connections`（viewer 以上）で既に読める
/// （こちらはレジストリ側の値）。載せない理由が無く、載せないと viewer が
/// 「今の値は記録されているのか」を確かめる手段が無い。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct ConnectionView {
    #[serde(flatten)]
    pub status: ConnectionStatusView,
    /// 走っている収集がこの接続をシミュレータ相手に動かしているか。
    /// `true` の接続の値は現在値・しきい値イベントには出るが、**データ
    /// ファイル（tstore）には記録されない**（`banto-collect` の約束。
    /// `crates/banto-collect/src/task.rs` の `if ctx.simulation { return; }`）。
    pub simulation: bool,
}

/// グループごとの収集の遅れの公開用の形（[`banto_collect::GroupTiming`]）。
/// 接続の収集を始めてからの値で、接続先やパスは含まない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct GroupTimingView {
    /// 動いている構成でグループを読んでいる接続（`conn:<id>`）。
    pub connection_key: String,
    /// 動いている構成の周期（ms）。
    pub period_ms: u64,
    /// これを超えて遅れて読み始めたら「遅れ」（周期の半分と 500 ms の短い方）。
    pub late_threshold_ms: u64,
    /// 担当した刻みの数。切断中・シミュレーション・書き込み失敗の刻みも入る。
    pub recorded: u64,
    /// 直近の遅れ（ms）。
    pub last_late_ms: u64,
    /// 最大の遅れ（ms）。
    pub max_late_ms: u64,
    /// 境界を超えた回数。
    pub over_count: u64,
    /// 遅れて飛ばした刻みの数。
    pub skipped: u64,
    /// 最大の遅れの内訳。まだ遅れたことが無ければ `null`。
    pub max_late_breakdown: Option<LateBreakdownView>,
    /// 直近の読取りに相手が答えるまでの時間（ms）。まだ読んでいないグループと、読取りをしない
    /// 接続（Hub 経由など）は `null`。
    pub last_read_ms: Option<u64>,
    /// その最大（ms）。
    pub max_read_ms: Option<u64>,
}

/// 読み始めの遅れの内訳の公開用の形（[`banto_collect::LateBreakdown`]）。`plcMs`・`wakeMs`・
/// `otherMs` の合計が遅れ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LateBreakdownView {
    /// 同じ接続の前の読取りの応答を待っていた時間（ms）。
    pub plc_ms: u64,
    /// 予定の時刻より遅く起きた時間（ms）。
    pub wake_ms: u64,
    /// そのほか（ms）。
    pub other_ms: u64,
    /// 同じ時間帯に、PC の見張り（何もしないスレッド）が動けなかった最大の時間（ms）。合計には
    /// 入らない。`null` は測れなかった（スレッドを起動できなかった）。
    #[schema(required = true)]
    pub pc_stall_ms: Option<u64>,
    /// 同じ時間帯に、収集の処理の見張りが動けなかった最大の時間（ms）。合計には入らない。
    pub runtime_stall_ms: u64,
}

impl From<banto_collect::LateBreakdown> for LateBreakdownView {
    fn from(from: banto_collect::LateBreakdown) -> Self {
        Self {
            plc_ms: from.plc_ms,
            wake_ms: from.wake_ms,
            other_ms: from.other_ms,
            pc_stall_ms: from.pc_stall_ms,
            runtime_stall_ms: from.runtime_stall_ms,
        }
    }
}

/// 値の保存の状態の公開用の形（[`banto_collect::SaveStatus`]）。収集を始めてからの値で、
/// グループごとでなく収集全体で 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SaveStatusView {
    /// 保存待ちの列にある行の数。
    pub queued_rows: u64,
    /// まだ確定していない行の数（列と書き手の中）。次の書き出しを待つ分があるので、ふだんも
    /// 0 とは限らない。
    pub unsaved_rows: u64,
    /// 捨てた行の累計（記録に残らない）。
    pub dropped_rows: u64,
    /// 書き手が断った行の累計（記録に残らない）。
    pub rejected_rows: u64,
    /// 保存に掛かる時間がこれ（ms）を超えたら「保存の遅れ」。
    pub late_threshold_ms: u64,
    /// 今、保存が終わるのを待っている最も古い行の待ち時間（ms）。待っていなければ `null`。
    pub current_wait_ms: Option<u64>,
    /// 直近の行の保存に掛かった時間（ms）。まだ無ければ `null`。
    pub last_save_ms: Option<u64>,
    /// その最大（ms）。今待っている分も含む。
    pub max_save_ms: u64,
    /// 保存の遅れが始まった回数。
    pub late_count: u64,
}

impl From<banto_collect::SaveStatus> for SaveStatusView {
    fn from(from: banto_collect::SaveStatus) -> Self {
        let ms = |time: std::time::Duration| time.as_millis() as u64;
        Self {
            queued_rows: from.queued_rows as u64,
            unsaved_rows: from.unsaved_rows as u64,
            dropped_rows: from.dropped_rows,
            rejected_rows: from.rejected_rows,
            late_threshold_ms: banto_collect::SaveStatus::late_threshold_ms(),
            current_wait_ms: from.current_wait().map(ms),
            last_save_ms: from.last_save.map(ms),
            max_save_ms: ms(from.max_save),
            late_count: from.late_count,
        }
    }
}

/// 収集の遅れの応答（[`CollectorService::timing_response`]）。JSON は [`Readout`] の形に `save` を
/// 足しただけで、既存の項目は変えない（[`ValuesResponse`] と同じ `flatten`）。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TimingResponse {
    #[serde(flatten)]
    pub readout: Readout<HashMap<String, GroupTimingView>>,
    /// 値の保存の状態。走っていなければ `null`。
    pub save: Option<SaveStatusView>,
}

impl From<GroupTiming> for GroupTimingView {
    fn from(timing: GroupTiming) -> Self {
        Self {
            late_threshold_ms: timing.late_threshold_ms(),
            connection_key: timing.connection_key,
            period_ms: timing.period_ms,
            recorded: timing.recorded,
            last_late_ms: timing.last_late_ms,
            max_late_ms: timing.max_late_ms,
            over_count: timing.over_count,
            skipped: timing.skipped,
            max_late_breakdown: timing.max_late_breakdown.map(Into::into),
            last_read_ms: timing.last_read_ms,
            max_read_ms: timing.max_read_ms,
        }
    }
}

/// ライフサイクルタスクが接続状態の問い合わせに返すもの（内部用）。
/// `statuses` と `simulated` を**同じ 1 回の応答**で返すのは、別々に読むと
/// 間に停止・再起動が挟まって食い違いうるため。
#[derive(Debug, Clone, Default)]
struct ConnectionSnapshot {
    statuses: HashMap<String, ConnectionStatus>,
    /// 起動時の計画でシミュレータ相手になった接続のキー（`conn:<id>`）。
    simulated: HashSet<String>,
}

/// 起動に使ったレジストリのスナップショットから、シミュレータ相手に
/// なる接続のキーを取り出す（**純関数**）。
///
/// 述語は `banto_collect::build_config_from` が計画に `simulation` を
/// 写す条件と同じ（**有効**で `simulation = true` の接続）。無効な接続は
/// そもそも計画に入らず状態の地図にも出ないので、ここに入っていても
/// 表示には影響しない。キーの綴り `conn:<id>` は `banto-collect` の
/// 状態・イベントの地図と同じ（このモジュールの doc「地図の鍵」）。
fn simulated_connection_keys(snapshot: &RegistrySnapshot) -> HashSet<String> {
    snapshot
        .connections
        .iter()
        .filter(|conn| conn.enabled && conn.simulation)
        .map(|conn| format!("conn:{}", conn.id))
        .collect()
}

/// `collect_events` 1 行の公開用の形（#383 段階2b / R1-C の C-3a）。
///
/// 列は `crates/banto-collect/migrations/0001_collect_events.sql` のとおり
/// （`id` / `ts` / `kind` / `connection_key` / `tag_key` / `level` / `value` /
/// `detail`）に、#532 で `banto_collect::migrate` が足した `limit_value` を加えたもので、
/// **`detail` だけを落としている** - 理由はこのモジュールの doc
/// 「公開用の型 - 何を載せ、何を落としたか」（自由文で、接続先やファイルパスを
/// 含みうる）。落とすのは型だけでなく
/// [`CollectorService::events`] の **SQL でも**（`SELECT` に `detail` が無い）。
///
/// `kind` / `level` を文字列のままにしているのは、**この表の語彙を決めている
/// のは `banto-collect` であって、このアプリではない**から
/// （`EventKind::as_str` が権威。DDL にも `CHECK` は無く、H4 で 4 種類が
/// スキーマ変更なしに足された）。ここで列挙型に写すと、`banto-collect` が
/// 種類を足すたびにこのアプリが**知らない種類を落とす**か失敗するようになる。
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CollectEventRow {
    pub id: i64,
    /// UTC epoch ミリ秒（`collect_events.ts`）。
    pub ts_ms: i64,
    /// `collection_started` / `plc_disconnected` / `threshold_entered` など
    /// （`banto_collect::EventKind::as_str` の綴り）。
    pub kind: String,
    /// `conn:<id>`。収集エンジン全体のイベント（開始・停止）では `None`。
    pub connection_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_name: Option<String>,
    /// `tag:<id>`。`threshold_*` だけ `Some`。
    pub tag_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_name: Option<String>,
    /// `H` / `HH` / `L` / `LL`（`threshold_*` だけ）。
    pub level: Option<String>,
    /// しきい値を跨いだ値（`threshold_*` だけ）。
    pub value: Option<f64>,
    /// 判定に使ったしきい値（その段の値。`threshold_*` だけ。#532）。
    /// `threshold_cleared` では離れた段の値。#532 より前に記録された行は `None`。
    pub limit_value: Option<f64>,
}

/// イベント一覧の 1 ページ分の要求。
///
/// **監査ログ一覧（`crate::audit`）の流儀に合わせる**（docs/archive/r1-plan.md の
/// R1-C「`collect_events` のイベント一覧ページ（banto 監査ログページの
/// 流儀）」）:
///
/// * 総件数は [`CollectEventList::total_count`] で返す（`crate::audit` の
///   `ListResult` と同じ綴り `totalCount`）、
/// * 既定の取得件数は **50**（[`COLLECT_EVENTS_DEFAULT_LIMIT`]。
///   `banto_core::Pagination` の既定と同じ）、
/// * 並び順は**新しい順**で固定（監査ログ画面の既定 `ts desc` と同じ）。
///
/// 監査ログ一覧と**違う**のは 2 点で、どちらも `GET` にしたことの帰結:
///
/// * 並べ替えは固定。H2 の出来事の正本は件数を 10 万件で打ち切るので、
///   絞り込み期間を指定してそれ以前の記録を読めるようにする。
/// * **取得件数に上限を掛ける**（[`COLLECT_EVENTS_MAX_LIMIT`]）。`?limit=` は
///   URL に誰でも書けるので、`limit` を素通しにすると 1 リクエストで表全体を
///   読み出せてしまう。`crate::audit` の `POST` は `admin` 限定だが、この口は
///   `viewer` にも開いている。
///
/// **`as_of_id` = スナップショット境界**（#409 レビュー P2-2）: 指定すると
/// `id <= as_of_id` の行**だけ**を数え、並べる。画面は 1 つの「世代」の
/// 最初の応答で返ってきた境界（[`CollectEventList::as_of_id`]）を固定して、
/// 同じ世代の後続ブロックすべてに渡す - そうしないと、ブロック取得の合間に
/// 先頭へイベントが追加されたとき、`OFFSET` がずれて**境界で行が重複し、
/// 末尾の行が一覧から漏れる**。未指定なら「その時点の最大 `id`」を境界に
/// する（[`CollectorService::events`] の doc）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventPage {
    pub offset: u64,
    pub limit: u64,
    pub as_of_id: Option<i64>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
}

impl EventPage {
    /// 未指定・範囲外を**黙って直す**（拒否しない）。画面のページャが
    /// 素直に使えるようにするための純関数で、単体で表テストしている。
    ///
    /// * `offset` 未指定 = 先頭から。**`i64` に収まるところまで**に丸める -
    ///   SQLite の `OFFSET` は符号付きで、そのまま渡すと巨大な値が負に化けて
    ///   **`OFFSET 0`（＝先頭ページ）として扱われる**。「行き過ぎたページ」は
    ///   0 件で返すべきで、黙って 1 ページ目を返してはいけない。
    /// * `limit` 未指定 = [`COLLECT_EVENTS_DEFAULT_LIMIT`]。
    /// * `limit` は `1..=`[`COLLECT_EVENTS_MAX_LIMIT`] に丸める（`0` を
    ///   そのまま通すと「0 件読めました」という**意味の無い `Ready`** に
    ///   なってしまう - それは 3 状態の言い分けを濁す）。
    pub fn new(offset: Option<u64>, limit: Option<u64>) -> Self {
        Self {
            offset: offset.unwrap_or(0).min(i64::MAX as u64),
            limit: limit
                .unwrap_or(COLLECT_EVENTS_DEFAULT_LIMIT)
                .clamp(1, COLLECT_EVENTS_MAX_LIMIT),
            as_of_id: None,
            from_ms: None,
            to_ms: None,
        }
    }

    /// スナップショット境界を付ける（`None` = 付けない = その時点の最大
    /// `id` を境界にする）。範囲は直さない - 負の値や存在しない大きな値は
    /// 「その境界で数えた集合」をそのまま返すだけで（負なら 0 件）、読み出せる
    /// 範囲は広がらない。
    pub fn as_of(self, as_of_id: Option<i64>) -> Self {
        Self { as_of_id, ..self }
    }

    /// 絞り込み期間。両端を含む。
    pub fn in_period(self, from_ms: Option<i64>, to_ms: Option<i64>) -> Self {
        Self {
            from_ms,
            to_ms,
            ..self
        }
    }

    /// 記録の有無や DB の状態にかかわらず、要求の期間を検査する。
    pub fn validate_period(self) -> Result<(), BantoError> {
        banto_historian::events::EventPeriod {
            from_ms: self.from_ms,
            to_ms: self.to_ms,
        }
        .validate()
        .map_err(BantoError::BadRequest)
    }
}

impl Default for EventPage {
    fn default() -> Self {
        Self::new(None, None)
    }
}

/// イベント一覧の 1 ページ分の応答（[`CollectorService::events`] の
/// `Readout::Ready` の `data`）。
///
/// `rows` / `totalCount` は `banto_core::ListResult` と**同じ綴り**（監査ログ
/// 一覧と同じ形）で、そこに**この応答が使ったスナップショット境界**
/// `asOfId` を 1 つ足したもの（#409 レビュー P2-2）。`ListResult` は
/// `banto-core` の型でフィールドを足せないので、同じ綴りの型をここに置く。
/// `Readout` の形は変えていない。
///
/// * `total_count` も `rows` も **`id <= as_of_id` で絞った集合**から取る。
/// * **表が空のときの `as_of_id` は `0`**: `collect_events.id` は
///   `INTEGER PRIMARY KEY AUTOINCREMENT` で 1 から振られるので、`0` は
///   「どの行も含まない境界」を意味する。`null` にしないのは、画面が
///   「境界を受け取った」と「まだ受け取っていない」を取り違えないため
///   （空の世代の後続ブロックも同じ `0` を渡せば、同じ空集合を読む）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CollectEventList {
    pub rows: Vec<CollectEventRow>,
    pub total_count: u64,
    pub as_of_id: i64,
    pub count_capped: bool,
    pub gap_in_period: bool,
    /// 最初の応答だけに含める。警報の引き取りを断った内部の理由は含めない。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alarm_gaps: Vec<AlarmGapSummary>,
    pub alarm_gaps_more: bool,
}

/// 警報履歴の欠け。通番と件数が分からないときは推定しない。
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AlarmGapSummary {
    pub producer: String,
    pub reason: String,
    pub first_day: String,
    pub last_day: String,
    pub seq: Option<[i64; 2]>,
    pub count: Option<i64>,
    pub event_id: Option<String>,
}

impl From<banto_historian::events::EventGap> for AlarmGapSummary {
    fn from(gap: banto_historian::events::EventGap) -> Self {
        let day = |d: banto_tstore::LocalDate| format!("{:04}-{:02}-{:02}", d.year, d.month, d.day);
        Self {
            producer: gap.producer,
            reason: gap.reason.as_str().to_owned(),
            first_day: day(gap.first_day),
            last_day: day(gap.last_day),
            seq: gap.seq.map(|(from, to)| [from, to]),
            count: gap.count,
            event_id: gap.producer_event_id,
        }
    }
}

/// ライフサイクルタスクへの**操作**の依頼。応答はそれぞれの `oneshot` に返す。
///
/// **応答の受信側が落ちても（呼び出し側のキャンセル）、タスクは処理を
/// 最後まで続ける** - `send` が `Err` になるだけ。それがこの設計の要点
/// （このモジュールの doc「ライフサイクルは専用タスクが所有する」）。
///
/// **読み取りはこの enum に入れない**（#408 レビュー P2-1）。理由は
/// [`ReadCommand`] と、このモジュールの doc「読み取りと操作でキューを
/// 分ける」。
///
/// 開始を含む 2 つ（`Start`・`Restart`）は、受付の札（[`StartTicket`]）を
/// 一緒に運ぶ（このモジュールの doc「終了の受付」）。
enum Command {
    Start(
        oneshot::Sender<Result<CollectorState, BantoError>>,
        StartTicket,
    ),
    Stop(oneshot::Sender<Result<CollectorState, BantoError>>),
    Restart(
        oneshot::Sender<Result<CollectorState, BantoError>>,
        StartTicket,
    ),
}

/// 終了の受付の印と、受け付け済みでまだ終わっていない開始の数（このモジュールの
/// doc「終了の受付」）。[`CollectorContext::admission`] の中身。
#[derive(Debug, Default)]
struct Admission {
    /// 終了の確認のための一時的な印。トレイの `AskAgain` で下ろす。
    confirm_hold: bool,
    /// 終了処理の取り消せない印。一度立てたら下ろさない。タスクも
    /// `Start`/`Restart` を処理する直前にこれを見る。
    ///
    /// どちらかが立っている間の受付（`start`・`restart`）は
    /// [`QUIT_IN_PROGRESS_MESSAGE`] で断る。
    shutting_down: bool,
    /// 受け付けた（[`StartTicket`] を払い出した）が、まだ処理し終えていない
    /// 開始の数。
    pending_starts: usize,
}

/// 開始の受付の札。払い出すと [`Admission::pending_starts`] が 1 増え、
/// `Drop` で 1 減る。コマンドに入れて運び、タスクがその開始を処理して状態を
/// 公開した後に落とす。投入に失敗した・キューごと捨てられた場合も、
/// コマンドと一緒に落ちるので数え残しが無い。
struct StartTicket {
    ctx: Arc<CollectorContext>,
}

impl Drop for StartTicket {
    fn drop(&mut self) {
        let mut admission = self.ctx.admission();
        admission.pending_starts = admission.pending_starts.saturating_sub(1);
    }
}

/// ライフサイクルタスクへの**読み取り**の依頼。**[`Command`] とは別のチャネル**
/// を通る（#408 レビュー P2-1。このモジュールの doc「読み取りと操作でキューを
/// 分ける」）。
///
/// 中身が 1 つなのは、キューを通る読み取りが接続状態しか無いため -
/// 現在値は葉に公開してあり（[`CurrentValuesHandle`]）、イベント一覧は
/// SQLite を直接読むので、どちらもこのタスクを経由しない。
enum ReadCommand {
    /// 接続状態の読み出し。`Collector::status` が `&Collector` を要求し、
    /// その中の `StatusMap` は `banto-collect` の `pub(crate)` なので、
    /// **ハンドルだけ葉へ持ち出すことができない**（このモジュールの doc
    /// 「現在値はキューから外して葉に公開する」の末尾）。
    ConnectionStatus(oneshot::Sender<Option<ConnectionSnapshot>>),
}

/// **操作用**キュー（[`Command`]）の深さ。ライフサイクル操作は人間の操作
/// 由来で秒に何度も来るものではないので、この深さが埋まるのは
/// 「タスクが 1 件の操作の中で長く止まっている」ときだけ。
///
/// 満杯になったら [`CollectorService::lifecycle`] が
/// [`COLLECT_ENQUEUE_TIMEOUT`] 付きで投入を試み、入らなかったら「**混雑により
/// 未受付**」という**エラー**を返す（`pending` にしない。#407 レビュー P2-1）。
///
/// **読み取りはこのキューに入らない**（#408 レビュー P2-1）- 入れていた頃は、
/// 閲覧のポーリングがここを埋めて**操作の投入を締め出していた**。
/// [`READ_QUEUE_DEPTH`] を参照。
const COMMAND_QUEUE_DEPTH: usize = 32;

/// **読み取り用**キュー（[`ReadCommand`]）の深さ。操作用
/// （[`COMMAND_QUEUE_DEPTH`]）とは**別のチャネル**で、**わざと小さい**。
///
/// **なぜ分けるのか（#408 レビュー P2-1）**: 読み取りは `viewer` にも開いた
/// ポーリングの口で、操作（`editor` 以上の開始・停止・再起動）とは**要求の
/// 性質も頻度も違う**。1 本のキューを共有していた C-3a では、
///
/// 1. 応答しない共有への `open` などで `start()` が長時間止まる、
/// 2. その間に画面が接続状態を 1 秒ごとにポーリングする。呼び出し側は
///    [`COLLECT_READ_TIMEOUT`] で待つのをやめて [`Readout::Unavailable`] を
///    受け取るが、**投入済みの要求はキューに残ったまま**、
/// 3. [`COMMAND_QUEUE_DEPTH`] 件が読み取りで埋まる、
/// 4. その後の `stop()` / `restart()` が [`ENQUEUE_BUSY_MESSAGE`] で
///    **未受付**になる、
///
/// という経路で「**閲覧が操作を締め出す**」ことが起きた。**読み取りの
/// 待ち時間に上限を掛けても、キューの中の要求数は減らない**（上限は
/// 呼び出し側が待つのをやめるだけ）ので、上限では直らない - 資源そのものを
/// 分けるしかない。
///
/// **枠が空くのは、タスクがその要求を取り出したときだけ**。呼び出し側が
/// [`COLLECT_READ_TIMEOUT`] で待つのをやめても枠は返さない（返す実装、
/// たとえば「打ち切ったら permit を解放する」にすると、**未処理の要求が
/// 再び積み上がる**だけで、分けた意味が無くなる）。枠が無い間の読み取りは
/// **待たずに** [`Readout::Unavailable`] で畳む - 「読めなかった」は
/// [`Readout`] に既にある正しい表現なので、**新しい状態は増やさない**。
///
/// **なぜ 4 か**: タスクが健全なら要求はミリ秒で捌けるので、普段はそもそも
/// 積まれない。積まれるのはタスクが止まっているときだけで、その間に何件
/// 溜めても答えは返らない（どれも [`COLLECT_READ_TIMEOUT`] で打ち切られる）
/// から、深さに価値が無い。それでも 1 にしないのは、**複数の画面・複数の
/// 経路（REST と Tauri）が同時にポーリングしうる**ため - 1 だと、正常時でも
/// 2 つ目の画面が毎回「読めませんでした」を見る。4 は「同時に覗く人数」の
/// 現実的な上限として取った。
const READ_QUEUE_DEPTH: usize = 4;

/// **読み出し**（[`CollectorService::connections`] /
/// [`CollectorService::events`]）が待つのをやめるまでの時間。
/// [`COLLECT_OPERATION_TIMEOUT`]（ライフサイクル操作の 30 秒）とは**別の
/// 上限**で、こちらの方がずっと短い。
///
/// **なぜ短いのか**: これは**ポーリングで引かれる口**（R1-D の監視画面が
/// 1 秒前後で現在値・接続状態を回す）。30 秒返らない口を 1 秒ごとに叩けば、
/// 飛行中の要求が積み上がるだけで画面は何も描けない - #400 で潰した
/// 「画面が固まる」の別の顔になる。**読み出しは「待つ」より「今は読めません
/// でしたと答える」方が正しい**（次の周回でまた聞けるので）。
///
/// **なぜ 2 秒か**:
///
/// * 健全なときの往復は**ミリ秒**。接続状態の読み出しはライフサイクルタスクが
///   キューから 1 件取り出して `HashMap` を `clone` するだけ、イベント一覧は
///   同居している SQLite の索引付き 1 ページ読み取り。秒を要する時点で異常。
/// * それでも 1 桁ミリ秒〜数百ミリ秒にしないのは、**正常だが一瞬混む**場面が
///   実際にあるため - 停止処理（接続タスクの join と最終 flush）や起動処理
///   （tstore を開く）の最中は、キューが数百ミリ秒単位で動かないことがある。
///   そこで毎回「読めませんでした」を出すと、画面が**正常時にちらつく**。
/// * 上を取って 5 秒・10 秒にしないのは、1 秒周期のポーリングで**飛行中の
///   要求が 5〜10 本重なる**から。2 秒なら最悪でも 2 本で、しかも利用者から
///   見て「一拍置いて『今は読めませんでした』が出る」応答になる。
///
/// **ライフサイクル操作の 30 秒をここに使い回さないこと。** あちらが長いのは
/// 応答しない共有への `open` を見限る値として選んだからで
/// （[`COLLECT_OPERATION_TIMEOUT`] の doc）、待っている相手も回数も違う。
pub const COLLECT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// イベント一覧の既定の取得件数。`banto_core::Pagination` の既定
/// （`limit: 50`）と同じ値 - 監査ログ一覧と体感を揃えるため
/// （[`EventPage`] の doc）。
pub const COLLECT_EVENTS_DEFAULT_LIMIT: u64 = 50;

/// イベント一覧の取得件数の**上限**。`?limit=` は URL に誰でも書けるので、
/// 素通しにすると 1 リクエストで `collect_events` 全体を読み出せてしまう
/// （この口は `viewer` にも開いている）。500 は「画面 1 ページぶんとしては
/// 十分に多く、表全体を一気に抜くには足りない」ところ。
pub const COLLECT_EVENTS_MAX_LIMIT: u64 = 500;

/// ライフサイクル操作の依頼を**キューに入れる**のを諦めるまでの時間
/// （[`COLLECT_OPERATION_TIMEOUT`] とは**別の上限**。#407 レビュー P2-1）。
///
/// **なぜ完了待ちと分けるのか**: この待ちが解けなかった場合、依頼は
/// **どこにも届いていない**。だから「まだ終わっていない」
/// （[`CollectOutcome::pending`]）ではなく「**受け付けられなかった**」と
/// 言い切るべきで、言い分けが違う以上、上限も別に持つのが素直
/// （このモジュールの doc「「受け付けた」とも言い切らない」）。
///
/// **なぜ 5 秒か（完了待ちの 30 秒より短い）**: ここで待っているのは
/// **I/O ではなく、ライフサイクルタスクがキューから 1 件取り出すこと**だけ。
/// 取り出した瞬間に空きができるので、
///
/// * タスクが手空きなら**即座**に入る、
/// * 読み出しや通常の `start`/`stop` が数件詰まっているだけなら、それらは
///   ミリ秒で捌けるので**やはりすぐ**入る、
/// * [`COMMAND_QUEUE_DEPTH`] 件が滞留したままということは、タスクが 1 件の
///   操作の中で長く止まっている（応答しない共有への open 等）という意味で、
///   **その滞留は最大で完了待ちの上限ぶん続きうる**。
///
/// 3 番目の場合に投入を待ち続けても得るものが無い - 待った末に入っても、
/// そこから完了待ちの 30 秒が**新たに**始まるので、呼び出し側の合計待ち時間が
/// 倍近くになるだけで、それは「固まっている」と区別が付かない。5 秒は通常の
/// キュー回転（ミリ秒）の 3 桁上にあって取りこぼしようがなく、かつ合計の
/// 最悪値を 35 秒に抑えて完了待ちの予算からほとんどはみ出させない。
///
/// **無期限の `send().await` には戻さないこと。** それは #400 で潰した
/// 「画面が永久に固まる」経路そのもので、しかも今度は「受付済み」と嘘を
/// つきながら固まる。
pub const COLLECT_ENQUEUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 混雑で依頼をキューに入れられなかったときの文言。
///
/// **定数にしているのは、テストが「未受付が明示されている」ことを
/// 文字列の部分一致ではなく等値で固定するため** - 「タスクが居ない」
/// （[`LIFECYCLE_GONE_MESSAGE`]）との読み分けが、テスト側でも実装側でも
/// 曖昧にならないようにする。
const ENQUEUE_BUSY_MESSAGE: &str =
    "収集の操作を受け付けられませんでした（処理が混み合っています）。\
     前の操作が終わるのを待って、もう一度お試しください（この操作は実行されていません）";

/// 終了の受付の印が立っている間（トレイの「終了」に同意した後・終了処理中）に
/// 開始（`start`・`restart`）を断ったときの文言。投入していないので
/// 「実行されていない」と言い切る（[`ENQUEUE_BUSY_MESSAGE`] と同じ扱い）。
/// テストが等値で固定するため定数にする。
pub const QUIT_IN_PROGRESS_MESSAGE: &str =
    "終了処理中のため、収集を開始できません（この操作は実行されていません）";

/// ライフサイクルタスクが居なくなっていた（= panic した。通常は起こらない）
/// ときの文言。**[`ENQUEUE_BUSY_MESSAGE`] と読み分けられること**が要点で、
/// どちらも「実行されていない」が、後者は再試行で直らない。
const LIFECYCLE_GONE_MESSAGE: &str =
    "収集サービスの内部タスクが停止しています（アプリを再起動してください）";

/// ライフサイクル操作（`start`/`stop`/`restart`）が**キューに入った後**、
/// 完了を待つのをやめるまでの時間。打ち切りの意味は [`CollectOutcome`] の
/// doc を参照（失敗ではない）。
///
/// **キューへの投入はこの上限の外**（[`COLLECT_ENQUEUE_TIMEOUT`]）。1 本で
/// 両方を包むと、**投げられもしなかった操作が `pending: true`（＝後から必ず
/// 実行される）で返る**ため（#407 レビュー P2-1）。
///
/// **なぜ上限が要るのか**: 操作の口を生やした以上、ここは #400 で潰した
/// 「画面が永久に固まる」経路そのものになる。往復の相手はライフサイクル
/// タスクで、そのタスクは `TsWriter::open_with_options`（tstore を開く）を
/// `await` する - `reject` ではなく**無応答**になりうる層なので、上限が
/// 無ければ呼び出し側は永久に返ってこない。
///
/// **なぜ 30 秒か**: 別の機械への HTTP/WS 往復の上限とは根拠が違い、こちらが待っているのは
/// **同じプロセスの中のローカル I/O** だけ -
///
/// * `build_config`: 同居している SQLite（レジストリ）の読み取り、
/// * `Collector::start`: `data.dir` の下に tstore の書き手を開く、
/// * `Collector::stop`: 接続タスクの join と最終 flush。
///
/// PLC への接続は**含まれない**（接続は別タスクで、`start` はその完了を
/// 待たない）。健全なローカルディスクならどれもミリ秒で、秒を要する時点で
/// 既に異常である。
///
/// それでも 1 桁秒にしないのは、**`data.dir` が外付け・ネットワークドライブを
/// 指しうる**ため（[`resolve_data_dir`] の doc - 絶対パス指定の主目的が
/// まさにそれ）。応答しない SMB 共有への open は、OS が諦めるまで数十秒
/// 単位で止まることがある。3 秒で切ると「少し遅いだけの共有」を毎回
/// 見限ってしまい、逆に分単位にすると固まっているのと区別が付かない。
/// 30 秒は「遅いが必ず終わるローカル I/O」の上に十分あり、かつ
/// 「利用者がアプリを壊れたと判断する前」に収まる。
///
/// 終了時の後始末（`src-tauri` の `EXIT_CLEANUP_BUDGET` = 5 秒）は**この値
/// より短い**ので、終了経路ではそちらが先に打ち切る - 意図どおり（窓を閉じた
/// 利用者を 30 秒待たせない）。
pub const COLLECT_OPERATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 収集エンジンを組み立てるのに要る材料と、外から読める状態。
/// **[`CollectorService`] とライフサイクルタスクの両方が `Arc` で持つ**
/// （[`Collector`] 本体だけはタスクの専有）。
struct CollectorContext {
    /// レジストリ（`plc_connections`/`collection_groups`/`tags`）と
    /// `collect_events` を同居させている、このアプリ唯一の SQLite プール。
    /// [`banto_collect::build_config`] の読み取り元であり、[`EventSink`] の書き込み先でもある。
    pool: SqlitePool,
    /// 保持期間の削除と停止を直列にするゲート（[`Published::writer`] の doc、
    /// [`CollectorService::prune_data_files_checked`]）。
    writer_gate: tokio::sync::Mutex<()>,
    /// 時系列ファイル（`banto-tstore`）の置き場。設定 `data.dir` を
    /// [`resolve_data_dir`] で解決したもの。
    data_dir: PathBuf,
    /// サービスだけ: 握った `data.dir`（辿らずに開いた子）。書き込みの確かめ・tstore の書き手・
    /// 保持期間の削除はこの握ったフォルダ基準で行う（#623 PR4。書き手は日付ファイルの本体・
    /// `-wal`・`-shm` を握ったまま開く。[`banto_tstore::DataPlace::Managed`]）。
    service_data_dir: Option<Arc<banto_safe_root::root::ManagedDir>>,
    /// `service_data_dir` の日付ファイルを握るときに確かめる記述子の形（設定 DB と同じ運用
    /// モードの形。`None` は確かめずに握る。#623 PR4）。
    service_data_expected: Option<banto_safe_root::DirAccess>,
    /// ストアのローテーションと現在値の Stale 判定が**同じ「今」**を見るための
    /// 時計。本番は [`SystemClock`]。
    clock: Arc<dyn Clock>,
    /// イベントの二系統出力（live broadcast + `collect_events` テーブル）。
    /// **[`Collector`] ではなくこのサービスが所有する**ので、
    /// [`CollectorService::subscribe_events`] で取った受信ハンドルは
    /// start/stop をまたいで生き続ける（banto-hub の `CollectorManager` が
    /// rebuild をまたいで `EventSink` を使い回しているのと同じ理由）。
    events: EventSink,
    event_history: CollectorEvents,
    options: CollectorOptions,
    /// 計画を組むドライバと、broker のセッションがダイヤルするドライバ
    /// （R2b-3a-3、docs/hub/driver/banto-hub-driver-io-design.md §8。host が
    /// `banto_drivers::builtin().registry` を [`crate::engine::EngineConfig::drivers`] で渡す）。
    drivers: Arc<banto_driver_api::DriverRegistry>,
    /// 収集が読む broker のセッション（R2b-3a-3、§8。以前は接続タスクが自分で
    /// ソケットを張っていた）。**最初の開始で作る**（[`CollectorService::new`] は
    /// ランタイムの外で呼ばれうる、[`CollectorInner::channels`] と同じ理由）。
    /// 停止で全部のセッションを閉じる（[`Lifecycle::stop`]）。
    sessions: OnceLock<BrokerSessions>,
    /// **テスト専用の差し替え**: `Some` なら broker を使わずにこの生成口で読む
    /// （偽のクライアント）。本番は常に `None`。
    factory_override: Option<ClientFactory>,
    /// **公開ロック（葉）**。**書くのは [`Lifecycle`] タスクだけ**なので、
    /// `Collector` の実体と食い違わない。読み取りはどこからでもよい
    /// （[`CollectorService::state`] / [`CollectorService::current_values`] は
    /// キューを通らない）。
    ///
    /// 状態と現在値ハンドルを**1 本のロックに同居**させている理由は、この
    /// モジュールの doc「ライフサイクルは専用タスクが所有する」の末尾。
    published: Mutex<Published>,
    /// 終了の受付の印と、受け付け済みの開始の数（このモジュールの doc
    /// 「終了の受付」）。**開始の受付と [`CollectorService::begin_quit_confirm`] を
    /// 直列にするロック**。中で `published` を読むことがある（順序は
    /// `admission` → `published` の一方向。`published` を握ったまま
    /// こちらを取る経路は無い）。
    admission: Mutex<Admission>,
    /// **テスト専用**（製品ビルドにはフィールドごと存在しない）: 起動処理を
    /// 「[`CollectorState::Starting`] を立てた直後・tstore を開く前」で
    /// 止められるゲート。[`COLLECT_OPERATION_TIMEOUT`] の受入条件
    /// （「解決しない起動」で打ち切りが返り、状態が `Starting` のまま残り、
    /// その後タスク側が完了すると追いつく）を、**実時間を待たずに**
    /// 固定するためだけのもの。
    ///
    /// 偽 [`ClientFactory`] では作れない: `Collector::start_with_sources` が `await` する
    /// のは `TsWriter` を開く往復で、`factory` が呼ばれるのは**その後に
    /// spawn される接続タスクの中**だから（`banto_collect::collector` の
    /// `start_with_client_factory`）。止めたい一点がクライアント生成の手前に
    /// あるので、ここに入れるしかない。
    #[cfg(test)]
    start_gate: Option<Arc<StartGate>>,
}

/// 収集イベントの保存先。正本を開けなかった場合も収集と live 通知は続ける。
#[derive(Clone)]
pub(crate) enum CollectorEvents {
    Legacy,
    Unavailable,
    Historian(Arc<crate::historian::event_writer::EventWriter>),
}

struct UnavailableEventDestination;

impl banto_collect::EventDestination for UnavailableEventDestination {
    fn submit(&self, event: CollectEvent, live: &broadcast::Sender<CollectEvent>) {
        let _ = live.send(event);
    }
}

/// **テスト専用**: [`CollectorContext::start_gate`] の実体。`entered` で
/// 「起動がその一点まで来た」ことを、`release` で「進んでよい」ことを
/// 待ち合わせる。`Notify::notify_one` は待ち手が居なければ permit を
/// 溜めるので、どちらが先でも取りこぼさない（テストモジュールの
/// `StopGate` と同じ作り）。
#[cfg(test)]
#[derive(Default)]
struct StartGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

/// 葉に置いてある「**キューを通らずに読めるもの**」。**書くのは
/// [`Lifecycle`] タスクだけ**で、書き口は [`CollectorContext::publish`] 1 本。
///
/// 2 つを同じ構造体（＝同じロック）に入れているのは、**食い違いを構造で
/// 防ぐ**ため: 別々のロックに分けると「状態は `Running` に上げたが現在値の
/// 公開を忘れた」「停止で状態だけ落として現在値が残った」が書けてしまう。
/// 1 本にして書き口を 1 つに絞れば、**片方だけ書く**コードがそもそも書けない。
struct Published {
    state: CollectorState,
    /// 走っているときだけ `Some`。[`Collector::current_values`] が返す
    /// 共有ハンドル（`Arc<RwLock<..>>` 包み）で、**タスクの外で保持してよい**
    /// （このモジュールの doc「現在値はキューから外して葉に公開する」）。
    current: Option<CurrentValuesHandle>,
    /// 走っているときだけ `Some`。[`Collector::timing_handle`] の収集の遅れの
    /// 統計。現在値と同じく状態と一緒に書き、読み取りキューは通さない。
    timing: Option<TimingHandle>,
    /// 走っているときだけ `Some`。いま使っている `TsWriter` への**弱い**参照。
    /// 保持期間の削除が、**書き手が今開いている日付のファイルを消さない**ために
    /// 書き手のロックの下で削除する（#538、[`CollectorService::prune_data_files_checked`]）。
    /// `current` と同じく状態と一緒に書く（[`CollectorContext::publish`]）。
    ///
    /// **強い参照（`Arc` や `watch::Receiver`）を持ってはいけない**:
    /// `Collector::stop` は「自分だけが持っている `Arc`」のときだけ
    /// `TsWriter::close`（最終 flush + 接続プールの close）を呼び、共有されて
    /// いると flush だけで済ませる。ここに強い参照が残ると、停止のたびに
    /// プールが閉じられず、Windows ではファイルが掴まれたままになる
    /// （`a_failed_restart_leaves_no_stale_exclusions` が OS error 32 で落ちた）。
    /// `watch::Receiver` もチャネル内に `Arc` の写しを保つので同じ。
    /// 書き手の入れ替え（`apply_config`）は ChronoGazer は使わない（反映は
    /// 停止 + 開始だけ）ので、起動時に取った参照が実行の間ずっと有効。
    writer: Option<std::sync::Weak<banto_tstore::TsWriter>>,
}

impl CollectorContext {
    /// tstore の置き場（書き手 #623 PR4・読み手の履歴 #623 PR7）。サービスは握った `data.dir`、ほかはパス。
    fn data_place(&self) -> banto_tstore::DataPlace {
        match &self.service_data_dir {
            Some(dir) => banto_tstore::DataPlace::Managed {
                dir: dir.clone(),
                expected: self.service_data_expected.clone(),
            },
            None => banto_tstore::DataPlace::Path(self.data_dir.clone()),
        }
    }

    /// [`Self::admission`] のロック。中身は数と真偽だけで、ロック中に panic
    /// しても壊れた値は残らないので、毒化は無視して中身を使う（札の `Drop`
    /// が panic の巻き戻し中に呼ばれても二重 panic にしないため）。
    fn admission(&self) -> std::sync::MutexGuard<'_, Admission> {
        self.admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 終了処理の取り消せない印が立っているか（タスクが `Start`/`Restart` を
    /// 処理する直前に見る）。
    fn shutting_down(&self) -> bool {
        self.admission().shutting_down
    }

    fn state(&self) -> CollectorState {
        self.published
            .lock()
            .expect("collector published lock poisoned")
            .state
            .clone()
    }

    /// 現在値ハンドルのスナップショット。**走っていなければ `None`**。
    fn current(&self) -> Option<CurrentValuesHandle> {
        self.published
            .lock()
            .expect("collector published lock poisoned")
            .current
            .clone()
    }

    /// 収集の遅れの統計のハンドル。**走っていなければ `None`**。
    fn timing(&self) -> Option<TimingHandle> {
        self.published
            .lock()
            .expect("collector published lock poisoned")
            .timing
            .clone()
    }

    /// 現在値ハンドルと、**同じ状態が持つ**外したタグのキー（#414 段階2）を
    /// **1 回のロックで**読む。別々に読むと、間に再起動が挟まって「新しい
    /// エンジンの現在値」に「前の起動の除外」を混ぜうる。走っていなければ
    /// `None`。
    fn current_with_excluded_tags(&self) -> Option<(CurrentValuesHandle, Vec<String>)> {
        let published = self
            .published
            .lock()
            .expect("collector published lock poisoned");
        let handle = published.current.clone()?;
        Some((handle, excluded_tag_keys(&published.state)))
    }

    /// **状態と現在値を必ず一緒に書く**唯一の口（[`Published`] の doc）。
    /// `current` は「走っているなら `Some`」で、`Running` 以外は必ず `None`。
    fn publish(&self, state: CollectorState, current: Option<CurrentValuesHandle>) {
        let mut published = self
            .published
            .lock()
            .expect("collector published lock poisoned");
        published.state = state;
        published.current = current;
        published.timing = None;
        published.writer = None;
    }

    /// [`Self::publish`] の、走っているとき用（書き手の受け口も一緒に公開する）。
    fn publish_running(
        &self,
        state: CollectorState,
        current: CurrentValuesHandle,
        timing: TimingHandle,
        writer: std::sync::Weak<banto_tstore::TsWriter>,
    ) {
        let mut published = self
            .published
            .lock()
            .expect("collector published lock poisoned");
        published.state = state;
        published.current = Some(current);
        published.timing = Some(timing);
        published.writer = Some(writer);
    }

    /// 収集が読む broker のセッション（最初の呼び出しで作る、
    /// [`Self::sessions`] の doc）。
    fn sessions(&self) -> &BrokerSessions {
        self.sessions.get_or_init(|| {
            BrokerSessions::new(self.drivers.clone(), self.options.broker_options())
        })
    }

    /// 張っている broker のセッションを全部閉じる（作っていなければ何もしない）。
    async fn stop_sessions(&self) {
        if let Some(sessions) = self.sessions.get() {
            sessions.stop_all().await;
        }
    }

    /// 走っている書き手の受け口。走っていなければ `None`。
    fn writer(&self) -> Option<std::sync::Weak<banto_tstore::TsWriter>> {
        self.published
            .lock()
            .expect("collector published lock poisoned")
            .writer
            .clone()
    }
}

/// [`CollectorService`] の実体。`CollectorService` はこれへの `Arc` 1 本だけを
/// 持つので、`Clone` しても**同じ収集エンジン**を指す（デスクトップの
/// コマンドと LAN の REST が別々のエンジンを立てない）。
struct CollectorInner {
    ctx: Arc<CollectorContext>,
    /// **テスト専用**: 開始の受付（札を取った直後）とキューへの投入の間で
    /// 止めるゲート（このモジュールの doc「受付から投入までの隙間」の回帰
    /// テスト用）。製品ビルドにはフィールドごと存在しない。
    #[cfg(test)]
    enqueue_gate: OnceLock<Arc<StartGate>>,
    /// ライフサイクルタスクへの 2 本の口。**初回の非同期操作で spawn する**
    /// （[`CollectorService::new`] は `tauri` の `setup` から**ランタイムの
    /// 外**で呼ばれるので、そこで `tokio::spawn` すると panic する）。
    /// `OnceLock` なので二重には立たない。
    channels: OnceLock<Channels>,
    /// 長い履歴の読み出し（[`history::HISTORY_LONG_READ_THRESHOLD_MS`] 超）の同時数を
    /// 絞る札（[`history::HISTORY_LONG_READ_PERMITS`] 枚）。短い読み出しは通らない。
    history_long_reads: Arc<tokio::sync::Semaphore>,
    /// **テスト専用**: 帳票の計算に渡す「今」（UTC ms）と固定のずれ（ms）。入れなければ
    /// 本番と同じ（[`server_now_ms`] と OS のタイムゾーン）。製品ビルドには存在しない。
    #[cfg(test)]
    report_clock: OnceLock<(i64, i64)>,
}

/// ライフサイクルタスクへの**2 本**の送信口。操作と読み取りでキューを分けて
/// いるので、[`OnceLock`] に入れるのはこの組（片方だけ先に作られる、という
/// 状態を作らないため）。分けた理由は [`READ_QUEUE_DEPTH`]。
struct Channels {
    /// 開始・停止・再起動（[`COMMAND_QUEUE_DEPTH`]・`send_timeout`）。
    commands: mpsc::Sender<Command>,
    /// 接続状態の読み出し（[`READ_QUEUE_DEPTH`]・`try_send`）。
    reads: mpsc::Sender<ReadCommand>,
}

/// 収集の動作設定とクライアント生成口。通常は既定値を使い、テストで差し替える。
#[derive(Default)]
struct CollectorTuning {
    options: CollectorOptions,
    factory_override: Option<ClientFactory>,
}

/// 収集エンジンのサービス層。`src-tauri` の `collect_*` コマンドと
/// `crate::rest` の `/api/collect*` ルーターが共有する - 他のサービスと同じ
/// 「service 層は tauri も axum も知らない」規約。
#[derive(Clone)]
pub struct CollectorService {
    inner: Arc<CollectorInner>,
}

impl CollectorService {
    /// 収集サービスを組み立てる。**この時点では何も起動しない**
    /// （`data_dir` も作らない。実際に開くのは [`Self::start`] の中の
    /// `TsWriter`）。
    ///
    /// `clock` を引数に取らないのは、`src-tauri`（このアプリ自身の新規依存を
    /// 持たない、という invariant）が [`SystemClock`] を名指しできないため。
    /// 本番の時計は 1 つしかないので、差し替えはテスト専用の
    /// `new_for_test` に閉じている。
    ///
    /// `drivers` は計画を組み、broker のセッションがダイヤルするドライバ
    /// （R2b-3a-3。host が `banto_drivers::builtin().registry` を詰める）。
    pub fn new(
        pool: SqlitePool,
        data_dir: PathBuf,
        drivers: Arc<banto_driver_api::DriverRegistry>,
    ) -> Self {
        Self::build(
            pool.clone(),
            data_dir,
            Arc::new(SystemClock),
            drivers,
            CollectorTuning::default(),
            None,
            CollectorEvents::Legacy,
        )
    }

    /// Service variant that keeps the validated child handle for this
    /// collector's entire lifetime, including stopped-writer pruning.
    ///
    /// #623 PR4: tstore の書き手もこの握ったフォルダの中で、日付ファイルを握ったまま開く
    /// （[`banto_tstore::DataPlace::Managed`]）。`expected` は握るときに確かめる記述子の形
    /// （設定 DB と同じ。`None` は確かめない）。
    pub fn new_for_service(
        pool: SqlitePool,
        data_dir: PathBuf,
        drivers: Arc<banto_driver_api::DriverRegistry>,
        held: Arc<banto_safe_root::root::ManagedDir>,
        expected: Option<banto_safe_root::DirAccess>,
    ) -> Self {
        Self::build(
            pool,
            data_dir,
            Arc::new(SystemClock),
            drivers,
            CollectorTuning::default(),
            Some((held, expected)),
            CollectorEvents::Legacy,
        )
    }

    /// ホストの共通起動口。正本を開いてから収集を組み立てる。
    pub(crate) fn with_event_history(
        pool: SqlitePool,
        data_dir: PathBuf,
        drivers: Arc<banto_driver_api::DriverRegistry>,
        service_data_dir: Option<(
            Arc<banto_safe_root::root::ManagedDir>,
            Option<banto_safe_root::DirAccess>,
        )>,
        clock: Arc<dyn Clock>,
        event_history: CollectorEvents,
    ) -> Self {
        Self::build(
            pool,
            data_dir,
            clock,
            drivers,
            CollectorTuning::default(),
            service_data_dir,
            event_history,
        )
    }

    pub(crate) fn event_history(&self) -> &CollectorEvents {
        &self.inner.ctx.event_history
    }

    pub(crate) fn note_pool(&self) -> &SqlitePool {
        &self.inner.ctx.pool
    }

    /// 計画を組むドライバ（`/tags` の除外の印も同じもので判定する、
    /// [`registry_exclusions`]）。
    pub fn drivers(&self) -> &Arc<banto_driver_api::DriverRegistry> {
        &self.inner.ctx.drivers
    }

    /// 時系列データの置き場（解決した `data.dir`。サービスが外部かどうかをログに出すため。
    /// #623 PR-3）。
    pub fn data_dir(&self) -> &Path {
        &self.inner.ctx.data_dir
    }

    fn build(
        pool: SqlitePool,
        data_dir: PathBuf,
        clock: Arc<dyn Clock>,
        drivers: Arc<banto_driver_api::DriverRegistry>,
        tuning: CollectorTuning,
        service_data_dir: Option<(
            Arc<banto_safe_root::root::ManagedDir>,
            Option<banto_safe_root::DirAccess>,
        )>,
        event_history: CollectorEvents,
    ) -> Self {
        let events = match &event_history {
            CollectorEvents::Legacy => EventSink::new(pool.clone()),
            CollectorEvents::Unavailable => {
                EventSink::with_destination(Arc::new(UnavailableEventDestination))
            }
            CollectorEvents::Historian(writer) => EventSink::with_destination(writer.clone()),
        };
        let (service_data_dir, service_data_expected) = match service_data_dir {
            Some((dir, expected)) => (Some(dir), expected),
            None => (None, None),
        };
        Self::from_context(CollectorContext {
            pool,
            data_dir,
            service_data_dir,
            service_data_expected,
            clock,
            events,
            event_history,
            options: tuning.options,
            drivers,
            sessions: OnceLock::new(),
            factory_override: tuning.factory_override,
            published: Mutex::new(Published {
                state: CollectorState::Stopped,
                current: None,
                timing: None,
                writer: None,
            }),
            writer_gate: tokio::sync::Mutex::new(()),
            admission: Mutex::new(Admission::default()),
            #[cfg(test)]
            start_gate: None,
        })
    }

    fn from_context(ctx: CollectorContext) -> Self {
        Self {
            inner: Arc::new(CollectorInner {
                ctx: Arc::new(ctx),
                #[cfg(test)]
                enqueue_gate: OnceLock::new(),
                channels: OnceLock::new(),
                history_long_reads: Arc::new(tokio::sync::Semaphore::new(
                    history::HISTORY_LONG_READ_PERMITS,
                )),
                #[cfg(test)]
                report_clock: OnceLock::new(),
            }),
        }
    }

    /// 起動時の自動開始（docs/archive/r1-plan.md の R1-C「起動時に build_config →
    /// start」）。`src-tauri` の `setup()` と [`crate::engine::EngineRuntime`]
    /// （`banto-serve`）が**共通で通る唯一の口**で、どちらも `spawn` して投げっぱなしにする
    /// （起動を待たせない）。
    ///
    /// **失敗しても起動は止めない**。握り潰しているように見えるが理由は
    /// 捨てていない - [`CollectorState::StartFailed`] に残るので
    /// `collect_status` / `GET /api/collect` から必ず見える。**収集対象 0 件は
    /// 失敗ではない**（[`CollectorState::NoTargets`]）ので何も言わない。
    ///
    /// 打ち切り（[`CollectOutcome::pending`]）も失敗ではないので、
    /// 「まだ終わっていない」とだけ言う。
    ///
    /// **レジストリが変わってもここは二度と呼ばれない** - 反映は明示的な
    /// [`Self::restart`] だけ（理由はこのモジュールの doc）。
    pub async fn autostart(&self) {
        match self.start().await {
            Ok(outcome) if outcome.pending => eprintln!(
                "banto: 起動時の収集の開始が{}秒以内に終わりませんでした（開始処理は続いています。状態は収集の状態表示で確認してください）",
                COLLECT_OPERATION_TIMEOUT.as_secs()
            ),
            Ok(_) => {}
            Err(err) => eprintln!("banto: 起動時の収集の開始に失敗しました: {err}"),
        }
    }

    /// 収集を開始する。
    ///
    /// 1. レジストリから構成を作る（[`banto_collect::build_config`]）。
    /// 2. **有効タグが 0 件なら [`CollectorState::NoTargets`]**（`Ok`）。
    ///    `Collector::start` には渡さない - このモジュール doc 参照。
    /// 3. それ以外は [`Collector`] を起動して [`CollectorState::Running`]。
    ///
    /// **既に走っているときは何もしない**（現在の状態をそのまま返す）。
    /// 二重起動を防いでいるのはロックではなく、ライフサイクルタスクが
    /// コマンドを**逐次**処理すること（このモジュール doc 参照）。
    ///
    /// `Err` を返すのは「起動を試みて失敗した」ときだけ。そのとき状態は
    /// [`CollectorState::StartFailed`] になり、**理由が残る**。
    ///
    /// [`COLLECT_OPERATION_TIMEOUT`] で待つのをやめた場合は `Err` ではなく
    /// [`CollectOutcome::pending`] が立つ（**打ち切りは失敗ではない**）。
    /// そのとき状態は [`CollectorState::Starting`] のままで、起動処理は
    /// タスク側で続いている。
    ///
    /// 終了の受付の印が立っていれば（[`Self::begin_quit_confirm`]）、投入せずに
    /// [`QUIT_IN_PROGRESS_MESSAGE`] の `Err` を返す（このモジュールの doc
    /// 「終了の受付」）。
    pub async fn start(&self) -> Result<CollectOutcome, BantoError> {
        let ticket = self.admit_start()?;
        #[cfg(test)]
        self.pause_before_enqueue_for_test().await;
        self.lifecycle(move |reply| Command::Start(reply, ticket))
            .await
    }

    /// 収集を停止する。**走っていなければ何もしない**（冪等）- 状態にも
    /// 触らないので、[`CollectorState::NoTargets`] や
    /// [`CollectorState::StartFailed`] の理由が `stop()` で消えることはない。
    ///
    /// `Err` は「最終 flush に失敗した」ときだけ返る。その場合でも
    /// **エンジンは確かに止まっている**ので状態は
    /// [`CollectorState::Stopped`] にする（状態は現実を写す）。
    ///
    /// **この `await` を途中でやめても停止は進む**（依頼はもうタスク側にある）。
    /// 終了フックの 5 秒予算が切れたときに起こるのがまさにこれで、待つのを
    /// やめるだけで join と最終 flush は続く。[`COLLECT_OPERATION_TIMEOUT`]
    /// で打ち切った場合も同じで、[`CollectOutcome::pending`] が立つだけ。
    pub async fn stop(&self) -> Result<CollectOutcome, BantoError> {
        self.lifecycle(Command::Stop).await
    }

    /// 停止してから開始する。**間に他の `start`/`stop` を割り込ませない** -
    /// タスク側で「停止 → 開始」を 1 つのコマンドとして処理するので、
    /// `stop().await` → `start().await` と 2 回に分けたときのような隙間が
    /// そもそも無い。
    ///
    /// 停止側の失敗（最終 flush）は**開始を中止する理由にしない** - ログに
    /// 出して開始へ進む。落ちるのは旧ファイルの未 flush 分だけで、それは
    /// 「新しい構成で収集を再開できるか」とは無関係だから（`banto-collect` の
    /// `apply_config` が同じ天秤で同じ側を選んでいる）。
    ///
    /// **レジストリ（接続・グループ・タグ）の変更を収集へ反映する唯一の口**
    /// でもある - CRUD が自動でこれを呼ぶことはしない（理由はこのモジュールの
    /// doc「起動時の自動開始と、「収集を再起動」だけが反映の口であること」）。
    ///
    /// 開始を含むので、終了の受付の印が立っていれば [`Self::start`] と同じく
    /// 投入せずに断る（止めもしない - 止めるのは終了処理の仕事）。
    pub async fn restart(&self) -> Result<CollectOutcome, BantoError> {
        let ticket = self.admit_start()?;
        #[cfg(test)]
        self.pause_before_enqueue_for_test().await;
        self.lifecycle(move |reply| Command::Restart(reply, ticket))
            .await
    }

    /// 終了の受付の印を立て、**開始の受付と同じロックの中で**、今忙しいか
    /// （受け付け済みでまだ終わっていない開始がある、または状態が
    /// `Starting`/`Running`）を返す（このモジュールの doc「終了の受付」）。
    /// 以降の `start`/`restart` は [`QUIT_IN_PROGRESS_MESSAGE`] で断られる。
    /// 冪等。キューを通らないので待たされない。
    pub fn begin_quit_confirm(&self) -> bool {
        let mut admission = self.inner.ctx.admission();
        admission.confirm_hold = true;
        admission.pending_starts > 0 || self.inner.ctx.state().is_collecting()
    }

    /// 確認のための一時的な印**だけ**を下ろす。トレイが「収集中」の文言で
    /// もう一度確かめるとき（`AskAgain`）だけ使う。終了処理の取り消せない印
    /// （[`Self::begin_shutdown`]）には触れないので、それが立っていれば開始は
    /// 断られ続ける。
    pub fn cancel_quit_confirm(&self) {
        self.inner.ctx.admission().confirm_hold = false;
    }

    /// 終了処理の取り消せない印を立て、同じロックの中で今忙しいかを返す
    /// （このモジュールの doc「終了の受付」）。以降の受付は断られ、タスクも
    /// この後に処理する `Start`/`Restart` を断る。下ろす口は無い。冪等。
    /// 終了処理は、これを立ててから終了の [`Self::stop`] を投入すること
    /// （その `stop` を終端の操作にするため）。
    pub fn begin_shutdown(&self) -> bool {
        let mut admission = self.inner.ctx.admission();
        admission.shutting_down = true;
        admission.pending_starts > 0 || self.inner.ctx.state().is_collecting()
    }

    /// テスト専用: 終了処理の取り消せない印（[`Self::begin_shutdown`]）が立って
    /// いるか（`crate::engine` の終了の順序のテストが見る）。
    #[cfg(test)]
    pub(crate) fn shutdown_marked(&self) -> bool {
        self.inner.ctx.shutting_down()
    }

    /// 開始の受付（このモジュールの doc「終了の受付」）。印（どちらか）が
    /// 立っていれば `Err`、立っていなければ受付数を 1 増やして札を返す。
    fn admit_start(&self) -> Result<StartTicket, BantoError> {
        let mut admission = self.inner.ctx.admission();
        if admission.confirm_hold || admission.shutting_down {
            return Err(BantoError::Other(QUIT_IN_PROGRESS_MESSAGE.to_string()));
        }
        admission.pending_starts += 1;
        Ok(StartTicket {
            ctx: self.inner.ctx.clone(),
        })
    }

    /// 現在の状態（**内部・診断用**）。**ネットワークもディスクも DB も
    /// 触らない**し、コマンドキューも通らないので、起動処理の最中でも
    /// 待たされない。
    ///
    /// [`CollectorState::StartFailed`] の `reason` を**持ったまま**返すので、
    /// **これをそのまま外へ出さないこと** - 状態の取得は必ず
    /// [`Self::state_view`] を通す（このモジュールの doc「内部の状態と、
    /// 状態取得で公開する形を分ける」）。
    pub fn state(&self) -> CollectorState {
        self.inner.ctx.state()
    }

    /// 現在の状態の**公開用の形**（[`CollectorStateView`]）。
    ///
    /// **状態を外へ返す経路は、REST（`GET /api/collect`）も Tauri
    /// （`collect_status`）も必ずここを通る** - 変換を 1 箇所に集めて、
    /// 経路によって公開する情報が割れないようにするため（#407 レビュー
    /// P2-2。[`COLLECT_AUDIT_RESOURCE`] や床の定数と同じ作法）。
    ///
    /// [`Self::state`] と同じく、ネットワークもディスクも DB もキューも
    /// 通らないので、画面はこれをポーリングしてよい。
    pub fn state_view(&self) -> CollectorStateView {
        CollectorStateView::from(&self.state())
    }

    /// 接続ごとの状態のスナップショット（**内部型のまま**）。
    ///
    /// * [`Readout::NotRunning`] - **タスクが「走っていない」と答えた**場合
    ///   だけ。空の `HashMap` を返して「接続 0 件」と混同させない
    ///   （docs/implementation-checklist.md §5）。
    /// * [`Readout::Unavailable`] - **読み取り用キューに枠が無かった**
    ///   （待たずに即決）、[`COLLECT_READ_TIMEOUT`] までに答えが返らなかった、
    ///   または**ライフサイクルタスクが居なくなっていた**（チャネルが閉じて
    ///   いる / 応答の送信側が drop された）。最後のものを「走っていない」に
    ///   しないのが #408 レビューの直し - 理由はこのモジュールの doc
    ///   「タスクが居ないことを『走っていない』と答えない」。
    /// * [`Readout::Ready`] - 答えが返った（0 件を含む）。
    ///
    /// ライフサイクルタスクに問い合わせるので、返るのは必ず「どれかの操作と
    /// 操作の間」の姿（操作の途中の [`Collector`] は見えない）。
    ///
    /// **投入は [`READ_QUEUE_DEPTH`] の読み取り専用チャネルへ `try_send`**
    /// （#408 レビュー P2-1）。操作用キューには**一切触らない**ので、
    /// この口をいくらポーリングしても `stop()` / `restart()` の投入を
    /// 締め出せない。枠が無いときに待たないのは、待てば結局
    /// [`COLLECT_READ_TIMEOUT`] で打ち切って同じ答えになるうえ、
    /// **待っている間に投入できてしまうと未処理の要求が積み上がる**から。
    ///
    /// 公開用の型に詰め替えて外へ出すのは [`Self::connections`] の側。
    async fn connection_status(&self) -> Readout<ConnectionSnapshot> {
        let (reply_tx, reply_rx) = oneshot::channel();
        match self
            .reads()
            .try_send(ReadCommand::ConnectionStatus(reply_tx))
        {
            Ok(()) => {}
            // 枠が無い = 直前の読み取りがまだ取り出されていない
            // （タスクが長い操作を抱えている）。**待たない。**
            Err(mpsc::error::TrySendError::Full(_)) => return Readout::Unavailable,
            // タスクが居ない（= panic した。通常は起こらない）。**「走って
            // いない」とは答えない** - 収集が止まった確証が無いどころか、
            // 接続タスクは生き残っている公算が大きい（このモジュールの doc
            // 「タスクが居ないことを「走っていない」と答えない」）。
            Err(mpsc::error::TrySendError::Closed(_)) => return Readout::Unavailable,
        }
        match tokio::time::timeout(COLLECT_READ_TIMEOUT, reply_rx).await {
            // **`NotRunning` を返すのはここだけ** - タスクが実際に
            // `self.collector` を見て「持っていない」と答えた場合。
            Ok(Ok(Some(snapshot))) => Readout::Ready { data: snapshot },
            Ok(Ok(None)) => Readout::NotRunning,
            // 応答の送信側が落ちた = タスクが居なくなった（上と同じ扱い）。
            Ok(Err(_reply_dropped)) => Readout::Unavailable,
            // 打ち切ったのは**この 1 回の待ち**だけ。依頼はキューに残って
            // いて、タスクが手空きになれば処理される（誰も受け取らないだけ）。
            // **枠が空くのはそのとき**で、ここでは返さない。
            Err(_elapsed) => Readout::Unavailable,
        }
    }

    /// 現在値キャッシュのハンドル。**走っていなければ `None`**（同上 -
    /// 「値がまだ無い」キャッシュを返して「0 件」に潰さない）。
    ///
    /// **同期**（C-3a）: 葉に公開してあるハンドルを `clone` するだけで、
    /// コマンドキューもディスクも触らない - **遅い `start()` の後ろで
    /// 待たされない**（このモジュールの doc「現在値はキューから外して葉に
    /// 公開する」）。ポーリングで引いてよい。
    pub fn current_values(&self) -> Option<CurrentValuesHandle> {
        self.inner.ctx.current()
    }

    /// 保持期間を過ぎたデータファイルのうち、`may_delete` が真を返したものだけを消す
    /// （[`banto_historian::retention`] 用、#538。#1306 段 3 の ② で判定つきに変えた。判定は
    /// [`banto_historian::archive::prune`] が組み立てる「2 段目に書き出して 24 時間たった日だけ」）。
    /// 収集が走っていれば、**書き手のロックの下で**判定と削除を続けて行う
    /// （[`banto_tstore::TsWriter::prune_files_checked`]。書き手が今開いている日付・未書き込みの
    /// 行がある日付のファイルは候補にもならない）。走っていなければ書き手が無いので、置き場で
    /// 直に（[`banto_tstore::DataPlace::prune_files_checked`]。ゲートを持つので、その間に収集が
    /// 始まって書き手ができることは無い）。どちらも同じ条件を `may_delete` に問う。
    pub async fn prune_data_files_checked<F, Fut>(
        &self,
        retention_days: u32,
        today: banto_tstore::LocalDate,
        may_delete: F,
    ) -> Result<banto_tstore::PruneReport, banto_tstore::TstoreError>
    where
        F: FnMut(banto_tstore::DataFileInfo) -> Fut + Send,
        Fut: std::future::Future<Output = bool> + Send,
    {
        self.prune_data_files_checked_as(
            retention_days,
            today,
            &banto_tstore::PruneAction::Delete,
            may_delete,
        )
        .await
    }

    /// [`Self::prune_data_files_checked`] の、真になった候補を `action` で片付ける版（#1306 ⑤b。
    /// 本番の保持の削除は [`banto_tstore::PruneAction::Evacuate`] で、消す代わりに退避へ移す。
    /// [`banto_historian::archive::prune`]）。
    pub async fn prune_data_files_checked_as<F, Fut>(
        &self,
        retention_days: u32,
        today: banto_tstore::LocalDate,
        action: &banto_tstore::PruneAction,
        may_delete: F,
    ) -> Result<banto_tstore::PruneReport, banto_tstore::TstoreError>
    where
        F: FnMut(banto_tstore::DataFileInfo) -> Fut + Send,
        Fut: std::future::Future<Output = bool> + Send,
    {
        // 停止と直列（`stop` が同じゲートを先に取る）。ゲートの下で書き手を
        // 掴む間は停止の close が待つ。書き手が既に無ければ（停止済み・
        // 起動前）、書き手としてファイルを開いている者は居ない。
        let _gate = self.inner.ctx.writer_gate.lock().await;
        // 書き手は自分の置き場（サービスは握った `data.dir`。#623 PR4）で消す
        // （握った版は付随の `-wal`・`-shm` も消す）。
        if let Some(writer) = self.inner.ctx.writer().and_then(|weak| weak.upgrade()) {
            return writer
                .prune_files_checked_as(retention_days, today, action, may_delete)
                .await;
        }
        let place = self.inner.ctx.data_place();
        place
            .prune_files_checked_as(retention_days, today, &[], action, may_delete)
            .await
    }

    /// tstore の置き場（#1306 段 3 の締める処理が、パスの置き場か・どのフォルダかを見る）。
    /// 起動時に解決した値で、実行中に設定を変えても再起動まで変わらない。
    pub fn data_place(&self) -> banto_tstore::DataPlace {
        self.inner.ctx.data_place()
    }

    /// 書き手が今開いている日付と未書き込みの行がある日付（#1306 段 3: 締めない日付）。
    /// 走っていなければ空。停止と直列にするため [`Self::prune_data_files_checked`] と同じゲートを取る。
    /// 返った後は古くなりうるので目安にだけ使う（[`banto_tstore::TsWriter::pinned_dates`]）。
    pub async fn pinned_data_dates(&self) -> Vec<banto_tstore::LocalDate> {
        let _gate = self.inner.ctx.writer_gate.lock().await;
        match self.inner.ctx.writer().and_then(|weak| weak.upgrade()) {
            Some(writer) => writer.pinned_dates().await,
            None => Vec::new(),
        }
    }

    // --- C-3a: 外向きの 3 つの読み出し口 ---------------------------------

    /// **現在値**（`GET /api/collect/values` / `collect_values`）。
    ///
    /// * 走っていない → [`Readout::NotRunning`]、
    /// * 走っている → [`Readout::Ready`]（**まだ 1 度も読めていなければ空の
    ///   `HashMap`** = 「0 件」という事実）。
    ///
    /// **[`Readout::Unavailable`] は返らない**（待つ相手が居ないので打ち切る
    /// ものが無い）。キーは `tag:<id>`。
    ///
    /// **#414 段階2: 開始時に外したタグも載る** - `value: null`・品質
    /// `invalid`・`ptimeMs: null`（[`CurrentSampleView::invalid`]）。載せない
    /// と「まだ 1 度も読めていない」（キーが無い）と区別が付かない。外した
    /// タグの一覧は**走っている状態が持つもの**（[`CollectorState::Running`]
    /// の `exclusions`）で、現在値ハンドルと同じロックで読む。
    pub fn values(&self) -> Readout<HashMap<String, CurrentSampleView>> {
        match self.inner.ctx.current_with_excluded_tags() {
            None => values_readout(None, &[]),
            Some((handle, excluded)) => values_readout(Some(handle.snapshot_readings()), &excluded),
        }
    }

    /// **現在値の応答**（`GET /api/collect/values` / `collect_values` が返すもの、
    /// R1-D の D-3b）: [`Self::values`] に**応答を作った時点のサーバーの時刻**
    /// （[`ValuesResponse::server_now_ms`]）を添える。
    ///
    /// 監視画面のトレンドは、表示の時計をこの時刻に合わせる。サンプルの
    /// `ptimeMs`（読みに行った時刻）を時計にすると、収集周期の長いタグでは
    /// サンプルの古さ（開いた時点で最大 1 周期）だけ時計が遅れ、次のサンプルで
    /// 時計が跳んで間の刻みが欠測に見える（PR #543 のレビュー P2）。
    pub fn values_response(&self) -> ValuesResponse {
        ValuesResponse {
            readout: self.values(),
            server_now_ms: server_now_ms(),
        }
    }

    /// **収集の遅れの統計**（`GET /api/collect/timing` / `collect_timing`）。
    /// グループごとの読取りの遅れ（キーは `grp:<id>`）と、収集全体の保存の状態。
    /// [`Self::values`] と同じくキューを通らないので、[`Readout::Unavailable`] は返らない。
    pub fn timing_response(&self) -> TimingResponse {
        match self.inner.ctx.timing() {
            None => TimingResponse {
                readout: Readout::NotRunning,
                save: None,
            },
            Some(handle) => TimingResponse {
                readout: Readout::Ready {
                    data: handle
                        .snapshot()
                        .into_iter()
                        .map(|(key, timing)| (key, GroupTimingView::from(timing)))
                        .collect(),
                },
                save: Some(handle.save_status().into()),
            },
        }
    }

    /// **接続状態**（`GET /api/collect/connections` / `collect_connections`）。
    ///
    /// 3 つの結末すべてを返しうる唯一の口:
    ///
    /// * 走っていない → [`Readout::NotRunning`]、
    /// * [`COLLECT_READ_TIMEOUT`] 以内にライフサイクルタスクが答えなかった →
    ///   [`Readout::Unavailable`]（**「失敗」でも「0 件」でもない**）、
    /// * 答えた → [`Readout::Ready`]。
    ///
    /// キューを通るのは、`banto-collect` が接続状態のハンドルを外に出して
    /// いないから（このモジュールの doc「現在値はキューから外して葉に公開
    /// する」の末尾）。ただし**通るのは読み取り専用のキュー**で、操作用の
    /// キューには触らない（#408 レビュー P2-1。[`READ_QUEUE_DEPTH`]）。
    /// キーは `conn:<id>`。
    pub async fn connections(&self) -> Readout<HashMap<String, ConnectionView>> {
        match self.connection_status().await {
            Readout::NotRunning => Readout::NotRunning,
            Readout::Unavailable => Readout::Unavailable,
            Readout::Ready { data } => connections_readout(Some(data)),
        }
    }

    /// **収集イベント一覧**（`GET /api/collect/events` /
    /// `collect_events_list`）: 出来事の正本の収集・上下限イベントの 1 ページを
    /// **新しい順**で返す。総件数は [`CollectEventList::total_count`]（`crate::audit` の一覧と
    /// 同じ綴り）。
    ///
    /// * 読めた → [`Readout::Ready`]（**0 件でも `Ready`**）、
    /// * 読めなかった（DB エラー / [`COLLECT_READ_TIMEOUT`] で打ち切り）→
    ///   [`Readout::Unavailable`]。
    ///
    /// **[`Readout::NotRunning`] は返らない** - イベントは過去の記録なので、
    /// 収集が止まっていても読める（このモジュールの doc「イベント一覧だけ
    /// 「走っていない」を返さない」）。
    ///
    /// **読めなかった理由は返さない**（`Err` にもしない）: この口は `viewer`
    /// にも開いていて、`sqlx` のエラー文言は DB ファイルのパスを含みうる -
    /// C-2 の P2（`StartFailed.reason` の漏れ）と同じ類なので、理由はサーバー
    /// 側のログにだけ出す。
    ///
    /// **スナップショット境界**（#409 レビュー P2-2。[`EventPage`] の
    /// `as_of_id`）: 件数も行も `id <= as_of_id` で絞る。未指定なら
    /// **その時点の最大 `id`** を境界にし、使った境界を
    /// [`CollectEventList::as_of_id`] で返す。この境界が集合のメンバーを
    /// 確定できるのは、`collect_events.id` が **`AUTOINCREMENT`**
    /// （`banto-collect` の `0001_collect_events.sql`）で、単調増加かつ削除
    /// されても再利用されないから - `ts` の並びとは無関係に「境界より後に
    /// 足された行」は必ず境界より大きい `id` を持つ。
    ///
    /// **「件数が増えたら全体を取り直す」方式にしなかった理由**: イベントが
    /// 流れ続けている間（接続が瞬断を繰り返しているなど、まさにこの一覧を
    /// 見たいとき）は毎回取り直しになり、**一覧が永久に読み終わらない** -
    /// 「回復導線が、必要なときだけ死ぬ」型になる。境界を固定すれば、新しい
    /// イベントは利用者が「再読み込み」した（新しい世代を始めた）ときに入る。
    ///
    /// **将来の制約**: 保持期間による削除（R0 §3.4、**まだ未実装**）が入ると、
    /// 古い行（小さい `id`）が消えて、境界を固定していても**末尾側の
    /// `OFFSET` がずれる**（数え直した件数も減る）。削除を実装するときは、
    /// この一覧の取得方法を見直すこと。今は何も消さないので、この問題は
    /// 起きない。
    pub async fn events(&self, page: EventPage) -> Readout<CollectEventList> {
        match self.event_history() {
            CollectorEvents::Unavailable => return Readout::Unavailable,
            CollectorEvents::Historian(writer) => {
                match tokio::time::timeout(
                    COLLECT_READ_TIMEOUT,
                    Self::read_event_store(writer.store(), page),
                )
                .await
                {
                    Ok(Ok(data)) => return Readout::Ready { data },
                    Ok(Err(err)) => eprintln!("banto: 収集イベントの読み出しに失敗しました: {err}"),
                    Err(_) => eprintln!("banto: 収集イベントの読み出しが時間切れになりました"),
                }
                return Readout::Unavailable;
            }
            CollectorEvents::Legacy => {}
        }
        match tokio::time::timeout(COLLECT_READ_TIMEOUT, self.read_events(page)).await {
            Ok(Ok(result)) => Readout::Ready { data: result },
            Ok(Err(err)) => {
                eprintln!("banto: 収集イベントの読み出しに失敗しました: {err}");
                Readout::Unavailable
            }
            Err(_elapsed) => {
                eprintln!(
                    "banto: 収集イベントの読み出しが{}秒以内に終わりませんでした",
                    COLLECT_READ_TIMEOUT.as_secs()
                );
                Readout::Unavailable
            }
        }
    }

    async fn read_event_store(
        store: &banto_historian::events::EventStore,
        page: EventPage,
    ) -> Result<CollectEventList, banto_historian::events::EventStoreError> {
        use banto_historian::events::{EventCategory, EventFilter, EventOrder, EventPeriod};
        let filter = EventFilter {
            period: EventPeriod {
                from_ms: page.from_ms,
                to_ms: page.to_ms,
            },
            categories: vec![
                EventCategory::Collection,
                EventCategory::Threshold,
                EventCategory::Store,
                EventCategory::Alarm,
            ],
            local_or_alarm: true,
            ..Default::default()
        };
        let list = store
            .list_events(
                &filter,
                EventOrder::NewestFirst,
                page.offset,
                page.limit as u32,
                page.as_of_id,
            )
            .await?;
        let (alarm_gaps, alarm_gaps_more) = if page.as_of_id.is_none() && list.gap_in_period {
            let gaps = store.alarm_gaps_in_period(filter.period).await?;
            (
                gaps.gaps.into_iter().map(AlarmGapSummary::from).collect(),
                gaps.more,
            )
        } else {
            (Vec::new(), false)
        };
        Ok(CollectEventList {
            rows: list
                .events
                .into_iter()
                .map(|event| {
                    if event.category == EventCategory::Alarm {
                        return CollectEventRow {
                            id: event.seq,
                            ts_ms: event.time_ms,
                            kind: format!("alarm:{}", event.kind),
                            connection_key: None,
                            connection_name: Some(event.producer),
                            tag_key: None,
                            tag_name: event
                                .payload
                                .as_ref()
                                .and_then(|payload| payload.get("alarm_id"))
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned),
                            level: None,
                            value: event.value,
                            limit_value: event.limit_value,
                        };
                    }
                    CollectEventRow {
                        id: event.seq,
                        ts_ms: event.time_ms,
                        kind: event.kind,
                        connection_key: event.connection_key,
                        connection_name: event.connection_name,
                        tag_key: event.tag_key,
                        tag_name: event.tag_name,
                        level: event.level,
                        value: event.value,
                        limit_value: event.limit_value,
                    }
                })
                .collect(),
            total_count: list.total_count,
            as_of_id: list.as_of_seq,
            count_capped: list.count_capped,
            gap_in_period: list.gap_in_period,
            alarm_gaps,
            alarm_gaps_more,
        })
    }

    /// [`Self::events`] の DB 側。**`SELECT` に `detail` が無い**のは意図で、
    /// あの列は接続先やファイルパスを含みうる自由文（このモジュールの doc
    /// 「公開用の型 - 何を載せ、何を落としたか」）。
    ///
    /// 並び順は `ts DESC, id DESC` 固定 - `ts` は同じミリ秒に複数行が並びうる
    /// ので、`id`（`AUTOINCREMENT` = 挿入順）で必ず一意に決める。ここが
    /// 曖昧だとページ境界で行が重複・欠落する。
    ///
    /// **境界の決定・行・件数を 1 つの読み取りトランザクションで行う**
    /// （#409 レビュー P2-2）: 境界を決めてから数えるまでの間に行が足されても、
    /// 3 つの問い合わせは同じデータ集合を見る。加えて行も件数も
    /// `id <= as_of_id` で絞っているので、境界より後の行はどちらにも入らない。
    async fn read_events(&self, page: EventPage) -> Result<CollectEventList, sqlx::Error> {
        let mut tx = self.inner.ctx.pool.begin().await?;
        // 表が空なら MAX(id) は NULL → 境界 0（どの行も含まない。
        // [`CollectEventList`] の doc）。
        let as_of_id = match page.as_of_id {
            Some(id) => id,
            None => sqlx::query_scalar::<_, Option<i64>>("SELECT MAX(id) FROM collect_events")
                .fetch_one(&mut *tx)
                .await?
                .unwrap_or(0),
        };
        let rows = sqlx::query_as::<_, CollectEventRow>(
            "SELECT id, ts AS ts_ms, kind, connection_key, NULL AS connection_name, tag_key, NULL AS tag_name, level, value, limit_value \
             FROM collect_events WHERE id <= ? AND (? IS NULL OR ts >= ?) AND (? IS NULL OR ts <= ?) \
             ORDER BY ts DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(as_of_id)
        .bind(page.from_ms)
        .bind(page.from_ms)
        .bind(page.to_ms)
        .bind(page.to_ms)
        .bind(page.limit as i64)
        .bind(page.offset as i64)
        .fetch_all(&mut *tx)
        .await?;
        // 総件数は**ページングの前**の件数（`crate::audit::AuditLogService::list`
        // と同じ形）で、**同じ境界で絞る**。画面のページャがこれを使う。
        let total_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM collect_events WHERE id <= ? AND (? IS NULL OR ts >= ?) AND (? IS NULL OR ts <= ?)")
                .bind(as_of_id)
                .bind(page.from_ms)
                .bind(page.from_ms)
                .bind(page.to_ms)
                .bind(page.to_ms)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(CollectEventList {
            rows,
            total_count: total_count as u64,
            as_of_id,
            count_capped: false,
            gap_in_period: false,
            alarm_gaps: Vec::new(),
            alarm_gaps_more: false,
        })
    }

    /// 収集イベントの live 購読。
    ///
    /// ここだけ `Option` ではないのは、[`EventSink`] を**[`Collector`] では
    /// なくこのサービスが所有している**から: 購読者は start/stop をまたいで
    /// 同じ受信ハンドルを使い続けられ、`collection_started` を取りこぼさない。
    /// 「イベントが流れてこない」＝「走っていない」ではないので、走っているか
    /// どうかは [`Self::state`] を見ること。
    pub fn subscribe_events(&self) -> broadcast::Receiver<CollectEvent> {
        self.inner.ctx.events.subscribe()
    }

    // --- ライフサイクルタスクへの依頼 ------------------------------------

    /// ライフサイクルタスクへの 2 本の口。**初回の呼び出しで spawn する** -
    /// [`Self::new`] は `tauri` の `setup`（tokio ランタイムの外）から呼ばれる
    /// ので、そこで `tokio::spawn` はできない。ここへ来る経路は全部 `async fn`
    /// の中なので、必ずランタイムの上にいる。
    ///
    /// **2 本まとめて作る**（[`Channels`]）: 操作用と読み取り用を別々に
    /// 遅延生成すると、タスクが片方だけを受け取った状態が作れてしまう。
    fn channels(&self) -> &Channels {
        self.inner.channels.get_or_init(|| {
            let (tx, rx) = mpsc::channel(COMMAND_QUEUE_DEPTH);
            let (read_tx, read_rx) = mpsc::channel(READ_QUEUE_DEPTH);
            let lifecycle = Lifecycle {
                ctx: self.inner.ctx.clone(),
                collector: None,
                simulated: HashSet::new(),
            };
            tokio::spawn(lifecycle.run(rx, read_rx));
            Channels {
                commands: tx,
                reads: read_tx,
            }
        })
    }

    /// **操作用**の送信口（[`COMMAND_QUEUE_DEPTH`]）。
    fn commands(&self) -> &mpsc::Sender<Command> {
        &self.channels().commands
    }

    /// **読み取り用**の送信口（[`READ_QUEUE_DEPTH`]）。閲覧のポーリングが
    /// 操作の投入を締め出さないよう、操作用と資源を共有しない。
    fn reads(&self) -> &mpsc::Sender<ReadCommand> {
        &self.channels().reads
    }

    /// `start`/`stop`/`restart` 共通の往復。3 つとも同じ 1 本を通る
    /// （ここが「操作の口を生やしたのに無応答で固まる」を塞ぐ唯一の場所）。
    ///
    /// **2 段階で、上限も 2 本**（#407 レビュー P2-1。一本化しないこと）:
    ///
    /// 1. **投入** - [`COLLECT_ENQUEUE_TIMEOUT`] 付きの `send_timeout`。
    ///    入らなかったら [`ENQUEUE_BUSY_MESSAGE`] の **`Err`**。ここで返る
    ///    ということは**依頼がどこにも届いていない**（タスクはこの操作を
    ///    知らないまま）ので、「受け付けられませんでした」と**言い切ってよい** -
    ///    `pending`（＝後から必ず実行される）にしてはいけない。
    /// 2. **完了待ち** - 投入に**成功した後**だけ [`COLLECT_OPERATION_TIMEOUT`]。
    ///    ここで打ち切ったときは `Err` にせず [`CollectOutcome::pending`] を
    ///    立て、**その時点の [`Self::state`]**（キューを通らない同期読み取り）を
    ///    載せて返す。依頼はもうタスク側にあるので、処理は最後まで進む。
    ///
    /// 旧実装は 1 本の上限で投入ごと包んでいたため、**キューが満杯で投げられ
    /// なかった操作まで `pending: true` で返し**、REST / Tauri はそれを
    /// `result: "ok"` で監査に残していた（モジュール doc「「受け付けた」とも
    /// 言い切らない」に再現手順）。
    ///
    /// タスクが居なくなっていたら（= panic した。通常は起こらない）
    /// **黙って成功にしない** - 投入時（`Closed`）も応答待ち中（送信側 drop）も
    /// [`LIFECYCLE_GONE_MESSAGE`] の `Err`。ここは C-2 から変えていない。
    async fn lifecycle(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<CollectorState, BantoError>>) -> Command,
    ) -> Result<CollectOutcome, BantoError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        // --- 1. 投入（ここで返る = 何も起きていない）---
        match self
            .commands()
            .send_timeout(make(reply_tx), COLLECT_ENQUEUE_TIMEOUT)
            .await
        {
            Ok(()) => {}
            Err(mpsc::error::SendTimeoutError::Timeout(_)) => {
                return Err(BantoError::Other(ENQUEUE_BUSY_MESSAGE.to_string()))
            }
            Err(mpsc::error::SendTimeoutError::Closed(_)) => {
                return Err(BantoError::Other(LIFECYCLE_GONE_MESSAGE.to_string()))
            }
        }
        // --- 2. 完了待ち（ここから先、依頼は必ず実行される）---
        match tokio::time::timeout(COLLECT_OPERATION_TIMEOUT, reply_rx).await {
            Ok(Ok(result)) => result.map(CollectOutcome::settled),
            Ok(Err(_reply_dropped)) => Err(BantoError::Other(LIFECYCLE_GONE_MESSAGE.to_string())),
            Err(_elapsed) => Ok(CollectOutcome::still_working(self.state())),
        }
    }

    /// テスト専用の組み立て口: 時計・チューニング・クライアント生成口を
    /// 差し替える。本番の [`Self::new`] を 1 本に保ったまま、テストが
    /// 短いタイムアウトと偽クライアントを使えるようにするためだけのもの。
    #[cfg(test)]
    fn new_for_test(
        pool: SqlitePool,
        data_dir: PathBuf,
        options: CollectorOptions,
        factory: ClientFactory,
    ) -> Self {
        Self::build(
            pool,
            data_dir,
            Arc::new(SystemClock),
            crate::test_support::drivers(),
            CollectorTuning {
                options,
                factory_override: Some(factory),
            },
            None,
            CollectorEvents::Legacy,
        )
    }

    /// **テスト専用**: [`Lifecycle`] タスクが**居なくなった**状態
    /// （= タスクが panic した後）を作る。2 本のチャネルを自前で作って
    /// **受信側だけ落とし**、送信側を [`CollectorInner::channels`] に
    /// 入れてしまうので、以降の `try_send` / `send_timeout` は必ず
    /// `Closed` になる。
    ///
    /// **タスクを spawn して本当に panic させる形は採らない**: そのためには
    /// panic する分岐を製品コードに用意することになり、`#[cfg(test)]` の
    /// 有無に関わらず「panic させる口」が増える。ここで再現したいのは
    /// 「**送信口は生きているが、受け手が居ない**」という観測可能な状態
    /// そのものなので、チャネルの形で直接作るのが最小。
    ///
    /// 葉（[`CollectorContext::published`]）には**何も書かない** - 呼び出し側の
    /// テストが「タスクが消える直前の状態」を自分で公開する。
    #[cfg(test)]
    fn new_for_test_without_lifecycle_task(
        pool: SqlitePool,
        data_dir: PathBuf,
        options: CollectorOptions,
        factory: ClientFactory,
    ) -> Self {
        let svc = Self::build(
            pool,
            data_dir,
            Arc::new(SystemClock),
            crate::test_support::drivers(),
            CollectorTuning {
                options,
                factory_override: Some(factory),
            },
            None,
            CollectorEvents::Legacy,
        );
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE_DEPTH);
        let (reads, read_rx) = mpsc::channel(READ_QUEUE_DEPTH);
        // **受け手を落とす** = タスクが消えた、と同じ観測になる。
        drop(command_rx);
        drop(read_rx);
        if svc
            .inner
            .channels
            .set(Channels { commands, reads })
            .is_err()
        {
            panic!("組み立て直後なのにチャネルが既に入っている");
        }
        svc
    }

    /// **テスト専用**: ライフサイクルタスクを起こさず、2 本のチャネルの
    /// **受信側を呼び出し元へ渡す**（取り出さない限りコマンドはキューに
    /// 残る）。「開始を受け付けてキューに入ったが、タスクがまだ取り出して
    /// いない」（状態は `Stopped` のまま）を作るためのもの
    /// （このモジュールの doc「終了の受付」）。
    #[cfg(test)]
    fn new_for_test_with_parked_lifecycle(
        pool: SqlitePool,
        data_dir: PathBuf,
    ) -> (Self, mpsc::Receiver<Command>, mpsc::Receiver<ReadCommand>) {
        let svc = Self::build(
            pool,
            data_dir,
            Arc::new(SystemClock),
            crate::test_support::drivers(),
            CollectorTuning::default(),
            None,
            CollectorEvents::Legacy,
        );
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE_DEPTH);
        let (reads, read_rx) = mpsc::channel(READ_QUEUE_DEPTH);
        if svc
            .inner
            .channels
            .set(Channels { commands, reads })
            .is_err()
        {
            panic!("組み立て直後なのにチャネルが既に入っている");
        }
        (svc, command_rx, read_rx)
    }

    /// **テスト専用**: 受付とキューへの投入の間で止めるゲートを付ける
    /// （[`CollectorInner::enqueue_gate`]）。
    #[cfg(test)]
    fn set_enqueue_gate(&self, gate: Arc<StartGate>) {
        if self.inner.enqueue_gate.set(gate).is_err() {
            panic!("enqueue_gate は 1 回だけ付ける");
        }
    }

    /// **テスト専用**: ゲートが付いていれば、受付の後・投入の前で止まる。
    #[cfg(test)]
    async fn pause_before_enqueue_for_test(&self) {
        if let Some(gate) = self.inner.enqueue_gate.get() {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
    }

    /// **テスト専用**: 受け付け済みでまだ処理し終えていない開始の数。
    #[cfg(test)]
    fn pending_starts(&self) -> usize {
        self.inner.ctx.admission().pending_starts
    }

    /// [`Self::new_for_test`] と同じだが、起動処理を [`StartGate`] で
    /// 止められる（[`CollectorContext::start_gate`] の doc 参照）。
    #[cfg(test)]
    fn new_for_test_gated(
        pool: SqlitePool,
        data_dir: PathBuf,
        options: CollectorOptions,
        factory: ClientFactory,
        gate: Arc<StartGate>,
    ) -> Self {
        let events = EventSink::new(pool.clone());
        Self::from_context(CollectorContext {
            pool,
            data_dir,
            service_data_dir: None,
            service_data_expected: None,
            clock: Arc::new(SystemClock),
            events,
            event_history: CollectorEvents::Legacy,
            options,
            drivers: crate::test_support::drivers(),
            sessions: OnceLock::new(),
            factory_override: Some(factory),
            published: Mutex::new(Published {
                state: CollectorState::Stopped,
                current: None,
                timing: None,
                writer: None,
            }),
            writer_gate: tokio::sync::Mutex::new(()),
            admission: Mutex::new(Admission::default()),
            start_gate: Some(gate),
        })
    }
}

/// 走っている [`Collector`] を**専有する**タスクの中身。
///
/// [`CollectorService`] のどのメソッドもここへコマンドを送るだけなので、
/// `Collector` はこの構造体の外に一度も出ない（`Arc` にも `Mutex` にも
/// 入っていない）。状態を書くのもここだけ。
struct Lifecycle {
    ctx: Arc<CollectorContext>,
    /// `None` = 走っていない。[`Collector::stop`] が `self` を消費するので
    /// `Option` + `take()`。
    collector: Option<Collector>,
    /// 走っている収集がシミュレータ相手に動かしている接続のキー（#413）。
    /// **起動に成功したときに**その起動が使ったスナップショットから控え、
    /// 停止で空にする。`collector` と同じくこのタスクだけが書くので、
    /// 接続状態の応答（[`ConnectionSnapshot`]）と食い違わない。
    simulated: HashSet<String>,
}

impl Lifecycle {
    /// コマンドを**逐次**処理する。1 つのコマンドを処理している間、次は
    /// 受け取らない - これが「新しい `start()` が前の `stop()` の完了前に
    /// 進まない」の全てで、そのためのロックは 1 つも要らない。
    ///
    /// **口は 2 本**（#408 レビュー P2-1）: 操作（[`Command`]）と読み取り
    /// （[`ReadCommand`]）。逐次処理であることは変わらない - 変わったのは
    /// 「**どちらのキューが埋まっても、もう一方の投入を妨げない**」こと
    /// （[`READ_QUEUE_DEPTH`] の doc に、共有していた頃に起きていたことを
    /// 書いてある）。
    ///
    /// `biased` で**操作を優先**する。読み取りが後回しになっても、呼び出し側は
    /// [`COLLECT_READ_TIMEOUT`] で打ち切って [`Readout::Unavailable`]
    /// （「今は読めませんでした」）と正しく畳めるが、操作の側には
    /// そういう逃げ道が無い（停止は実行されなければならない）。
    ///
    /// [`CollectorService`] が全部 drop されると `Sender` が落ち、この
    /// ループが抜けてタスクが終わる（2 本は [`Channels`] に同居しているので
    /// 一緒に落ちる）。そのとき走っている [`Collector`] は
    /// `stop()` されずに drop される（接続タスクは切り離される）が、これは
    /// サービスごと捨てられる場面 = プロセス終了時だけで、正規の終了経路は
    /// `shutdown_app_state` が明示的に [`CollectorService::stop`] を通る。
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut reads: mpsc::Receiver<ReadCommand>,
    ) {
        loop {
            tokio::select! {
                // 操作を先に見る（上の doc）。
                biased;
                command = commands.recv() => {
                    let Some(command) = command else { break };
                    match command {
                        // `send` の `Err`（呼び出し側が待つのをやめた）は捨てる。
                        // **処理そのものはもう終わっている**ので、誰も受け取らなく
                        // ても状態と実体は一致している。
                        //
                        // 開始の札は**処理し終えて状態を公開した後**に落とす
                        // （このモジュールの doc「終了の受付」- 落とした時点で
                        // `begin_quit_confirm` は公開済みの状態を読める）。
                        //
                        // 処理の直前に終了処理の取り消せない印を確かめ、立って
                        // いれば断る（このモジュールの doc「受付から投入までの
                        // 隙間」- 終了の `stop` の後ろに並んだ開始を走らせない）。
                        Command::Start(reply, ticket) => {
                            let result = if self.ctx.shutting_down() {
                                Err(BantoError::Other(QUIT_IN_PROGRESS_MESSAGE.to_string()))
                            } else {
                                self.start().await
                            };
                            drop(ticket);
                            let _ = reply.send(result);
                        }
                        Command::Stop(reply) => {
                            let _ = reply.send(self.stop().await);
                        }
                        Command::Restart(reply, ticket) => {
                            let result = if self.ctx.shutting_down() {
                                Err(BantoError::Other(QUIT_IN_PROGRESS_MESSAGE.to_string()))
                            } else {
                                self.restart().await
                            };
                            drop(ticket);
                            let _ = reply.send(result);
                        }
                    }
                }
                read = reads.recv() => {
                    let Some(read) = read else { break };
                    match read {
                        // **枠が空くのはここ**（要求を取り出した瞬間）。
                        // 呼び出し側が待つのをやめても枠は返らない
                        // （[`READ_QUEUE_DEPTH`] の doc）。
                        ReadCommand::ConnectionStatus(reply) => {
                            let _ = reply.send(self.collector.as_ref().map(|c| {
                                ConnectionSnapshot {
                                    statuses: c.status(),
                                    simulated: self.simulated.clone(),
                                }
                            }));
                        }
                    }
                }
            }
        }
    }

    async fn start(&mut self) -> Result<CollectorState, BantoError> {
        // 二重起動の防止。逐次処理なので「見た直後に誰かが起動していた」は
        // 起こらない。
        if self.collector.is_some() {
            return Ok(self.ctx.state());
        }

        // **tstore を開く前に**「起動中」を立てる。呼び出し側が
        // [`COLLECT_OPERATION_TIMEOUT`] で待つのをやめたあと `state()` が
        // `Stopped` を返すと嘘になる（起動処理はここで続いている）ため -
        // このモジュールの doc「無応答への上限」。ここから必ず
        // `Running` / `NoTargets` / `StartFailed` のどれかへ抜ける。
        //
        // 現在値は**まだ公開しない**（`None`）。エンジンはこれから開くので、
        // 「起動中」に現在値が読めたら嘘になる - C-3a の読み出しはこのとき
        // `Readout::NotRunning` と答える。
        self.ctx.publish(CollectorState::Starting, None);

        // **テスト専用**の一時停止点。製品ビルドにはこのブロックごと
        // 存在しない（`CollectorContext::start_gate` の doc）。
        #[cfg(test)]
        if let Some(gate) = self.ctx.start_gate.clone() {
            gate.entered.notify_one();
            gate.release.notified().await;
        }

        // 読み込み → 組み立て の 2 段をここで分けて呼ぶのは、**計画を組んだ
        // のと同じスナップショット**からシミュレータ相手の接続を控えるため
        // （#413。別に読み直すと、間に入った編集で表示と実体が食い違う）。
        // 除外の一覧（#414 段階2）も**同じ組み立ての戻り値**なので、計画と
        // 一覧が別のレジストリを見ることは無い。読み込みの失敗は従来どおり
        // `fail_start` へ。
        let snapshot = match RegistrySnapshot::load(&self.ctx.pool).await {
            Ok(snapshot) => snapshot,
            Err(err) => return Err(self.fail_start(err)),
        };
        // #532（2026-10-08 オーナー決定）: しきい値はタグ定義の列ではなく、記録計の
        // 側のタグごとの設定（`crate::tag_thresholds`）から読む。**開始の時点の**
        // 設定で判定する（保存しても走っている収集には反映されず、「収集を再起動」で
        // 反映 - タグの保存と同じ約束）。読めなければ開始の失敗にする（しきい値を
        // 黙って外して動かすと、警報が出ないことに気付けない）。
        let thresholds = match crate::tag_thresholds::collect_thresholds(&self.ctx.pool).await {
            Ok(thresholds) => thresholds,
            Err(err) => return Err(self.fail_start(CollectError::Registry(err))),
        };
        // #414 段階2（2026-09-23 オーナー決定）: 不正な接続・グループ・タグは
        // **外して残りを動かす**。組み立て自体はもう失敗しない（外した分は
        // `exclusions` に入る）。banto-hub が使う厳格版 `build_config_from`
        // は変えていない。除外の判定はしきい値に依らない
        // （`build_config_lenient_from` と同じ解釈器）。
        let (mut config, exclusions) =
            build_config_lenient_with_thresholds(&snapshot, &thresholds, &self.ctx.drivers);
        let exclusions = exclusion_views(&exclusions);

        // 「収集対象なし」は **`Collector::start` に渡す前に**分岐する。
        // 渡すと `CollectError::Config` になり、本物の構成エラーと同じ入れ物に
        // 入ってしまう。**数えるのはタグ** - 組み立てはタグが空の有効グループも
        // 計画に残すので、`group_count()` では「有効グループ 1・有効タグ 0」を
        // 素通りさせてしまう（#406 レビュー P2。このモジュール doc 参照）。
        //
        // **全部外れた場合もここ**（#414 段階2）: 有効なタグが 1 件も残らない
        // なら `NoTargets`。`StartFailed` にはしない - 起動を試みて失敗したの
        // ではなく、動かすものが残らなかった。外した一覧は状態に持たせるので
        // 画面から見える。
        if config.tag_count() == 0 {
            let state = CollectorState::NoTargets { exclusions };
            self.ctx.publish(state.clone(), None);
            return Ok(state);
        }

        let groups = config.group_count();
        let tags = config.tag_count();
        let tag_keys = config.tag_keys();
        // 計画と同じ開始時点のスナップショットから、当時の名称・単位を控える。
        if let CollectorEvents::Historian(writer) = &self.ctx.event_history {
            use crate::historian::event_writer::{EventNames, TagName};
            writer.set_names(EventNames {
                connections: snapshot
                    .connections
                    .iter()
                    .map(|connection| (format!("conn:{}", connection.id), connection.name.clone()))
                    .collect(),
                tags: snapshot
                    .tags
                    .iter()
                    .map(|tag| {
                        (
                            format!("tag:{}", tag.id),
                            TagName {
                                name: tag.name.clone(),
                                unit: tag.unit.clone(),
                            },
                        )
                    })
                    .collect(),
            });
        }
        // R2b-3a-3（docs/hub/driver/banto-hub-driver-io-design.md §8）: PLC の接続は broker の
        // セッションを通して読む。計画のどの接続にもセッションを用意し（シミュレーション
        // の接続はシミュレータのアドレスへ。banto-hub の `BrokerSimRegistry` と同じ形）、
        // そのハンドルを読む生成口を渡す。
        let (factory, stale) = match &self.ctx.factory_override {
            Some(factory) => (factory.clone(), Vec::new()),
            None => {
                let sync = self.ctx.sessions().sync(&snapshot, &mut config).await;
                for (id, reason) in &sync.failures {
                    eprintln!(
                        "banto: ブローカーセッションの起動に失敗しました (接続 {id}): {reason}"
                    );
                }
                (sync.factory, sync.stale)
            }
        };
        let collector = match Collector::start_in(
            config,
            self.ctx.data_place(),
            self.ctx.clock.clone(),
            self.ctx.events.clone(),
            self.ctx.options,
            factory,
            None,
        )
        .await
        {
            Ok(collector) => collector,
            // tstore を開けない等。除外の一覧は `StartFailed` に持たせない
            // （走っている構成が無い）- 一覧は捨てられ、次の開始で組み直す
            // ので、古い一覧が残ることもない。不正な設定そのものは `/tags`
            // の印（[`registry_exclusions`]）で引き続き分かる。
            Err(err) => {
                // 開いたセッションも閉じる（収集していないのに PLC と繋いだまま
                // にしない）。
                self.ctx.stop_sessions().await;
                return Err(self.fail_start(err));
            }
        };
        // 前の実行から残ったセッションのうち、もう計画に無いもの（停止で全部
        // 閉じるので、通常は空）。
        if let Some(sessions) = self.ctx.sessions.get() {
            sessions.remove(&stale).await;
        }

        // **成功を確かめてから**状態を上げる（先に Running にして失敗時に
        // 降ろす、という順序にしない - docs/implementation-checklist.md §6
        // の「失敗経路での状態の落とし方」）。
        //
        // 現在値ハンドルの**公開はここ**（C-3a）。`Running` と同じ
        // `publish` 呼び出しで書くので、「走っているのに現在値が読めない」
        // という食い違いが起こらない（[`Published`] の doc）。
        let current = collector.current_values();
        let timing = collector.timing_handle();
        // 弱い参照にして、すぐ `Receiver` と一時的な `Arc` を手放す
        // （[`Published::writer`] の doc）。
        let writer = Arc::downgrade(&collector.writer_handle().borrow());
        self.collector = Some(collector);
        self.simulated = simulated_connection_keys(&snapshot);
        let state = CollectorState::Running {
            groups,
            tags,
            tag_keys,
            exclusions,
        };
        self.ctx
            .publish_running(state.clone(), current, timing, writer);
        Ok(state)
    }

    async fn stop(&mut self) -> Result<CollectorState, BantoError> {
        let Some(collector) = self.collector.take() else {
            // 走っていない: 状態は触らない（`NoTargets` / `StartFailed` の理由を
            // 握り潰さないため）。
            return Ok(self.ctx.state());
        };

        // ここから先は誰にも中断されない（呼び出し側が消えてもこのタスクは
        // 生きている）ので、`take()` 済み・状態は `Running` のまま、という
        // 食い違いが残ることはない。
        // 保持期間の削除と**直列にする**: 削除が書き手を掴んだまま停止が
        // `TsWriter::close` に進むと、共有扱いになって close されない
        // （[`Published::writer`] の doc）。逆に、停止の途中（close の最中）に
        // 書き手なしの削除が走ることも無くなる。
        // （ゲートは `ctx` の `Arc` の写し越しに握る - 下で `self` を可変で
        // 借りる `self.simulated.clear()` と並べるため。）
        let ctx = Arc::clone(&self.ctx);
        let _prune_gate = ctx.writer_gate.lock().await;
        let result = collector.stop().await;
        // R2b-3a-3: 収集のタスクが止まった後に broker のセッション（とシミュレータ）を
        // 閉じる。以前は接続タスクが自分のソケットを閉じていた。止めた収集のために
        // PLC と繋いだままにしない。
        ctx.stop_sessions().await;
        self.simulated.clear();
        // 止まったことは確定なので、flush の成否に関わらず `Stopped` にする。
        // **現在値ハンドルの取り下げもここ**（C-3a）- 停止が実体まで終わって
        // から降ろすので、停止処理の最中はまだ最後の値が読める（止まったのに
        // 読める、という逆の嘘にはならない）。
        self.ctx.publish(CollectorState::Stopped, None);
        match result {
            Ok(()) => Ok(CollectorState::Stopped),
            Err(err) => Err(collect_error(err)),
        }
    }

    async fn restart(&mut self) -> Result<CollectorState, BantoError> {
        if let Err(err) = self.stop().await {
            eprintln!(
                "banto: 収集の再起動中、停止側の後始末に失敗しました（開始は続行します）: {err}"
            );
        }
        self.start().await
    }

    /// 起動の失敗を状態に焼き付けて、同じ理由を `Err` として返す。
    /// **[`CollectError`] の文言をそのまま捨てない**。
    fn fail_start(&self, err: CollectError) -> BantoError {
        let reason = err.to_string();
        self.ctx.publish(
            CollectorState::StartFailed {
                reason: reason.clone(),
            },
            None,
        );
        collect_error_with_reason(err, reason)
    }
}

/// 現在値の「走っていない / 読めて 0 件 / 読めて N 件」の言い分け（**純関数**）。
///
/// [`CollectorService::values`] から切り出してあるのは、**状態の総当たりを
/// 表で固定する**ため（docs/implementation-checklist.md §5「判断は純関数に
/// 出して、状態の総当たりを表でテストする」）。`None` = 走っていない、
/// `Some(空)` = 走っているがまだ 1 件も読めていない（**0 件という事実**）。
///
/// `excluded` は開始時に外したタグのキー（#414 段階2）で、走っているときだけ
/// `invalid` として足す。外したタグは収集計画に入っていないので `samples` に
/// 同じキーは来ないが、来ても `invalid` を優先する（設定が不正で読んでいない、
/// が事実なので）。
/// 現在値の応答（[`CollectorService::values_response`]）。JSON は [`Readout`] の
/// 形（`{"state": ..., "data": ...}`）に `serverNowMs` を**足しただけ**で、既存の
/// 項目は変えない（`flatten`）。`serverNowMs` は `state` によらず必ず載る。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct ValuesResponse {
    #[serde(flatten)]
    pub readout: Readout<HashMap<String, CurrentSampleView>>,
    /// 応答を作った時点のサーバーの時刻（UTC epoch ミリ秒。サンプルの
    /// `ptimeMs` と同じ時計）。
    pub server_now_ms: i64,
}

/// サーバーの今（UTC epoch ミリ秒）。時計が 1970 年より前を指すという
/// あり得ない場合だけ 0。
fn server_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn values_readout(
    snapshot: Option<HashMap<String, CurrentReading>>,
    excluded: &[String],
) -> Readout<HashMap<String, CurrentSampleView>> {
    match snapshot {
        None => Readout::NotRunning,
        Some(samples) => {
            let mut data: HashMap<String, CurrentSampleView> = samples
                .iter()
                .map(|(key, sample)| (key.clone(), CurrentSampleView::from(sample)))
                .collect();
            for key in excluded {
                data.insert(key.clone(), CurrentSampleView::invalid());
            }
            Readout::Ready { data }
        }
    }
}

/// 状態が持つ除外のうち、**タグ**のキー（`tag:<id>`）。接続・グループごと
/// 外れたタグ（`connectionExcluded` / `groupExcluded`）も含む - どれも
/// 「設定のせいで読んでいないタグ」。`Running` 以外は空。
fn excluded_tag_keys(state: &CollectorState) -> Vec<String> {
    match state {
        CollectorState::Running { exclusions, .. } => exclusions
            .iter()
            .filter(|exclusion| exclusion.unit == ExclusionUnitView::Tag)
            .map(|exclusion| exclusion.key.clone())
            .collect(),
        _ => Vec::new(),
    }
}

/// 接続状態の同じ言い分け（**純関数**）。`None` = **タスクが「走っていない」と
/// 答えた**、`Some(空)` = 走っているが接続タスクがまだ 1 件も状態を書いて
/// いない。
///
/// **「読めなかった」はここには来ない** - 打ち切りも**タスクが居ない**場合も
/// [`CollectorService::connection_status`] の側で [`Readout::Unavailable`] に
/// なる（#408 レビュー。このモジュールの doc「タスクが居ないことを「走って
/// いない」と答えない」）。ここは「**答えが返ってきた**」あとの言い分けだけを
/// 担う。
fn connections_readout(
    status: Option<ConnectionSnapshot>,
) -> Readout<HashMap<String, ConnectionView>> {
    match status {
        None => Readout::NotRunning,
        Some(snapshot) => Readout::Ready {
            data: snapshot
                .statuses
                .iter()
                .map(|(key, status)| {
                    (
                        key.clone(),
                        ConnectionView {
                            status: ConnectionStatusView::from(status),
                            simulation: snapshot.simulated.contains(key),
                        },
                    )
                })
                .collect(),
        },
    }
}

/// [`CollectError`] をこのアプリの共通エラー型へ。`Registry` は元々
/// [`BantoError`] なのでそのまま戻し（検証エラーの `field_errors` を
/// 文字列に潰さない）、それ以外は文言を保つ。
fn collect_error(err: CollectError) -> BantoError {
    let reason = err.to_string();
    collect_error_with_reason(err, reason)
}

fn collect_error_with_reason(err: CollectError, reason: String) -> BantoError {
    match err {
        CollectError::Registry(inner) => inner,
        _ => BantoError::Other(reason),
    }
}

/// 設定 `data.dir` を実際のディレクトリへ解決する。
///
/// 既定値は相対パス `"./data/history"`（[`crate::settings::default_data_dir`]）なので、そのまま使うと
/// **プロセスの作業ディレクトリ**（デスクトップアプリでは何であるか分からない
/// 場所）に時系列ファイルを作ってしまう。そこで**相対パスは `base`
/// （アプリのデータディレクトリ）からの相対**として解決する。絶対パスが
/// 設定されていればそれをそのまま使う（運用で外付けドライブを指したい、が
/// この設定の主目的）。
///
/// 空文字・空白だけは「未設定」とみなし、既定の `"./data/history"` と同じ場所にする。
pub fn resolve_data_dir(base: &Path, configured: &str) -> PathBuf {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return base.join("data").join("history");
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::init_db_memory;
    use crate::test_support::TempDir;
    use banto_collect::{BackoffConfig, CurrentSample};
    use banto_collect::{CollectClient, ReadBatch};
    use banto_driver_api::{BoxFuture, FatalError, TagSpec, Value};
    use banto_tags::{
        CollectionGroupInput, CollectionGroupService, PlcConnectionInput, PlcConnectionService,
        TagInput, TagService,
    };
    use banto_tstore::WriterOptions;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    /// 現在値の表テスト用: `last_good_ms` を持たない（`None`）読み取りに包む。
    fn readings(samples: HashMap<String, CurrentSample>) -> HashMap<String, CurrentReading> {
        samples
            .into_iter()
            .map(|(key, sample)| {
                (
                    key,
                    CurrentReading {
                        sample,
                        last_good_ms: None,
                        source_time_ms: None,
                        quality_since_ms: None,
                    },
                )
            })
            .collect()
    }

    /// **#531 レビュー**: 「最後に値を受け取った時刻」（`lastGoodMs`）は
    /// `ptimeMs`（読みに行った時刻。`bad` でも進む）とは別にそのまま載る。
    /// 切断中（`bad`）は最後の good の時刻、一度も受け取っていなければ `null`、
    /// 外したタグ（`invalid`）も `null`。
    #[test]
    fn values_carry_the_last_good_time_separately_from_the_attempt_time() {
        let reading = |value, ptime_ms, quality, last_good_ms| CurrentReading {
            sample: CurrentSample {
                value,
                ptime_ms,
                quality,
            },
            last_good_ms,
            // ChronoGazer does not use the device time; same as the receive time.
            source_time_ms: last_good_ms,
            quality_since_ms: None,
        };
        let data: HashMap<String, CurrentReading> = [
            (
                "tag:1".to_string(),
                reading(None, 9_000, Quality::Bad, Some(1_000)),
            ),
            (
                "tag:2".to_string(),
                reading(None, 9_000, Quality::Bad, None),
            ),
            (
                "tag:3".to_string(),
                reading(Some(2.0), 1_000, Quality::Stale, Some(1_000)),
            ),
            (
                "tag:4".to_string(),
                reading(Some(3.0), 9_000, Quality::Good, Some(9_000)),
            ),
        ]
        .into_iter()
        .collect();
        let json = serde_json::to_value(values_readout(Some(data), &["tag:5".to_string()]))
            .expect("serialize");
        let row = |key: &str| json["data"][key].clone();
        assert_eq!(
            row("tag:1"),
            serde_json::json!({ "value": null, "ptimeMs": 9_000, "quality": "bad", "lastGoodMs": 1_000 })
        );
        assert_eq!(
            row("tag:2"),
            serde_json::json!({ "value": null, "ptimeMs": 9_000, "quality": "bad", "lastGoodMs": null }),
            "一度も受け取っていないのに時刻が付いている"
        );
        assert_eq!(row("tag:3")["lastGoodMs"], 1_000);
        assert_eq!(row("tag:4")["lastGoodMs"], 9_000);
        assert_eq!(
            row("tag:5"),
            serde_json::json!({ "value": null, "ptimeMs": null, "quality": "invalid", "lastGoodMs": null })
        );
    }

    /// 速い・決定的なチューニング。`banto-collect` の `tests/integration.rs`
    /// の `fast_options` と同じ意図（**テストの中で実時間を待たない**ための
    /// もので、待ち合わせのための sleep はどのテストにも書いていない）。
    fn fast_options() -> CollectorOptions {
        CollectorOptions {
            backoff: BackoffConfig {
                base: Duration::from_millis(20),
                max: Duration::from_millis(100),
            },
            connect_timeout: Duration::from_millis(100),
            response_timeout: Duration::from_millis(100),
            writer_options: WriterOptions::default(),
        }
    }

    /// 接続しに行かない偽クライアント（R2b-3a-3: broker のセッションの代わり。
    /// [`CollectorService::new_for_test`] がこれを渡すと broker を使わない）。
    /// **実 PLC を模さない**（一巡の確認は
    /// C-4（`tests/collect_roundtrip.rs` と
    /// `e2e/tests/user-simulator-roundtrip.spec.ts`）のハーネスの仕事）が、
    /// 「収集対象があるときに `Collector` が確かに
    /// 立ち上がる」を実ネットワーク無しで押さえるために使う。
    struct OfflineClient;

    impl CollectClient for OfflineClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::F64(1.0))).collect()) })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            Box::pin(async {})
        }
    }

    fn offline_factory() -> ClientFactory {
        Arc::new(|_key: &str| Box::new(OfflineClient) as Box<dyn CollectClient>)
    }

    /// 停止の途中で**確実に**止まってくれるゲート。接続タスクの graceful
    /// exit は `client.disconnect().await` を通るので、そこを塞ぐと
    /// [`Collector::stop`]（接続タスクの join → 最終 flush）が中で止まる。
    ///
    /// **1 回だけ**効く（`armed`）: 同じテストの中で立て直した 2 本目の
    /// エンジンの後始末まで塞ぐと、テストが終われなくなるため。
    ///
    /// 実時間は一切待たない - 「入った」も「開けた」も [`Notify`] で
    /// 待ち合わせる（`notify_one` は待ち手が居なければ permit を溜めるので、
    /// どちらが先でも取りこぼさない）。
    struct StopGate {
        entered: Notify,
        release: Notify,
        armed: AtomicBool,
    }

    impl StopGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: Notify::new(),
                release: Notify::new(),
                armed: AtomicBool::new(true),
            })
        }

        /// 偽クライアントの `disconnect` から呼ばれる。
        async fn pass(&self) {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
        }

        /// 停止処理が「実体の停止」の途中まで進んだことを待つ。
        async fn wait_entered(&self) {
            self.entered.notified().await;
        }

        fn release(&self) {
            self.release.notify_one();
        }
    }

    /// [`OfflineClient`] と同じだが、切断だけ [`StopGate`] を通る。
    struct GatedClient {
        gate: Arc<StopGate>,
    }

    impl CollectClient for GatedClient {
        fn connect(&mut self) -> BoxFuture<'_, Result<(), FatalError>> {
            Box::pin(async { Ok(()) })
        }

        fn read_batch<'a>(&'a mut self, specs: &'a [TagSpec]) -> BoxFuture<'a, ReadBatch> {
            Box::pin(async move { Ok(specs.iter().map(|_| Ok(Value::F64(1.0))).collect()) })
        }

        fn disconnect(&mut self) -> BoxFuture<'_, ()> {
            let gate = self.gate.clone();
            Box::pin(async move { gate.pass().await })
        }
    }

    fn gated_factory(gate: &Arc<StopGate>) -> ClientFactory {
        let gate = gate.clone();
        Arc::new(move |_key: &str| {
            Box::new(GatedClient { gate: gate.clone() }) as Box<dyn CollectClient>
        })
    }

    /// 「[`COLLECT_OPERATION_TIMEOUT`] に掛からずに終わった」ことを確かめて、
    /// 結果の状態だけ取り出す。打ち切りを扱わないテスト（この下のほとんど）が
    /// **`pending` を見落とさない**ようにするための一手間 - 素通しにすると、
    /// 上限が誤って効いている回帰を「状態が違う」という遠い形でしか
    /// 検出できない。
    fn settled(outcome: CollectOutcome) -> CollectorState {
        assert!(
            !outcome.pending,
            "上限に掛からない前提のテストで打ち切られた: {outcome:?}"
        );
        outcome.status
    }

    /// 接続状態の読み出しから「**読めた結果**」だけを取り出す。
    /// `None` = 走っていない、`Some` = 走っている（0 件を含む）。
    ///
    /// **打ち切り（[`Readout::Unavailable`]）は panic させる** - このヘルパを
    /// 使うテストはどれも「タスクが手空きのはず」の場面で呼んでおり、そこで
    /// 打ち切られるのは足場の前提が崩れている。素通しして `None` に潰すと、
    /// **「走っていない」と見分けが付かなくなる**（読み取りが詰まる回帰を
    /// 「エンジンが立っていない」と読み違える）。
    async fn statuses(svc: &CollectorService) -> Option<HashMap<String, ConnectionStatus>> {
        match svc.connection_status().await {
            Readout::NotRunning => None,
            Readout::Ready { data } => Some(data.statuses),
            Readout::Unavailable => {
                panic!("接続状態の読み出しが打ち切られた（手空きのはずの場面）")
            }
        }
    }

    /// いま溜まっているイベントの種類を全部取り出す（待たない）。
    fn drain(rx: &mut broadcast::Receiver<CollectEvent>) -> Vec<banto_collect::EventKind> {
        let mut kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            kinds.push(event.kind);
        }
        kinds
    }

    fn kind_count(kinds: &[banto_collect::EventKind], kind: banto_collect::EventKind) -> usize {
        kinds.iter().filter(|k| **k == kind).count()
    }

    fn count_kind(
        rx: &mut broadcast::Receiver<CollectEvent>,
        kind: banto_collect::EventKind,
    ) -> usize {
        kind_count(&drain(rx), kind)
    }

    async fn service(dir: &TempDir) -> (SqlitePool, CollectorService) {
        let pool = init_db_memory().await.expect("init_db_memory");
        let svc = CollectorService::new_for_test(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
        );
        (pool, svc)
    }

    /// [`service`] と同じだが、切断を [`StopGate`] で塞げるサービス。
    async fn gated_service(dir: &TempDir) -> (SqlitePool, CollectorService, Arc<StopGate>) {
        let pool = init_db_memory().await.expect("init_db_memory");
        let gate = StopGate::new();
        let svc = CollectorService::new_for_test(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            gated_factory(&gate),
        );
        (pool, svc, gate)
    }

    /// 指定した種類のイベントが来るまで待つ。**実時間を待たない**
    /// （broadcast の受信で待ち合わせるだけ）。
    async fn wait_for(rx: &mut broadcast::Receiver<CollectEvent>, kind: banto_collect::EventKind) {
        loop {
            let event = rx.recv().await.expect("イベント購読が切れた");
            if event.kind == kind {
                return;
            }
        }
    }

    /// 有効な接続 1 と、その下の**有効グループ 1**をレジストリに入れる
    /// （**タグは作らない**）。グループ id を返すので、テストが自分で
    /// 「タグ 0 件」「無効タグだけ」といった構成を組める。
    async fn seed_enabled_group(pool: &SqlitePool) -> i64 {
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "PLC1".to_string(),
                protocol: "modbus-tcp".to_string(),
                // 127.0.0.1:1 は何も listen していない予約ポート。
                // `offline_factory` を使うのでそもそも誰も dial しない。
                host: "127.0.0.1".to_string(),
                port: 1,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("create plc connection");
        let group = CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "G1".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("create collection group");
        group.id
    }

    /// [`seed_enabled_group`] のグループにタグを 1 本足す。
    /// `address` を呼び出し側が決められるので、「解釈できないアドレス」で
    /// 構成組み立ての失敗も作れる。`enabled` で無効タグも作れる。
    async fn seed_tag(pool: &SqlitePool, group_id: i64, address: &str, enabled: bool) {
        TagService::new(pool.clone())
            .create(TagInput {
                comment: None,
                name: "T1".to_string(),
                collection_group_id: group_id,
                address: address.to_string(),
                data_type: "i16".to_string(),
                string_length: None,
                string_encoding: "utf8".to_string(),
                raw_lo: None,
                raw_hi: None,
                eng_lo: None,
                eng_hi: None,
                unit: None,
                decimals: 0,
                enabled,
                writable: false,
                write_kind: None,
                tag_kind: "plc".to_string(),
                expression: None,
                retain: false,
                expected_revision: None,
            })
            .await
            .expect("create tag");
    }

    /// 有効な接続 1 / グループ 1 / **有効タグ 1** - 「走る」構成。
    async fn seed_one_tag(pool: &SqlitePool, address: &str) {
        let group_id = seed_enabled_group(pool).await;
        seed_tag(pool, group_id, address, true).await;
    }

    /// [`seed_tag`] の名前を選べる版。戻り値はタグ id。**アドレスは
    /// 検証されない**（`banto_tags` のサービスはアドレスの書式を見ない。
    /// 保存時の検証（#418）は REST / Tauri の層にある）ので、保存時の検証より
    /// 前に入った不正なタグ（#414 段階2 の対象）をそのまま作れる。
    async fn seed_named_tag(pool: &SqlitePool, group_id: i64, name: &str, address: &str) -> i64 {
        let input = TagInput {
            comment: None,
            name: name.to_string(),
            collection_group_id: group_id,
            address: address.to_string(),
            data_type: "i16".to_string(),
            string_length: None,
            string_encoding: "utf8".to_string(),
            raw_lo: None,
            raw_hi: None,
            eng_lo: None,
            eng_hi: None,
            unit: None,
            decimals: 0,
            enabled: true,
            writable: false,
            write_kind: None,
            tag_kind: "plc".to_string(),
            expression: None,
            retain: false,
            expected_revision: None,
        };
        TagService::new(pool.clone())
            .create(input)
            .await
            .expect("create tag")
            .id
    }

    /// `data.dir`（[`service`] の `dir/data`）の場所に**ファイル**を置き、
    /// tstore の書き手が開けない（= `Collector::start` が失敗する）ように
    /// する。既にディレクトリがあれば消してから置く。
    fn block_data_dir(dir: &TempDir) {
        let path = dir.path().join("data");
        if path.is_dir() {
            std::fs::remove_dir_all(&path).expect("remove data dir");
        }
        std::fs::write(&path, b"not a directory").expect("block data dir");
    }

    /// **C-1 の一番大事な受入条件**: 有効な収集対象が 1 件も無いときは
    /// 「収集対象なし」であって、**エラーではない**。
    ///
    /// 反証（回帰の検出）: `Lifecycle::start` の `tag_count() == 0` 分岐を
    /// 消して `Collector::start` の `CollectError::Config` をそのまま返す実装に
    /// 戻すと、`start()` が `Err` を返すのでこのテストは `expect` で落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn no_enabled_targets_is_a_state_of_its_own_not_an_error() {
        let dir = TempDir::new();
        let (_pool, svc) = service(&dir).await;

        let state = settled(
            svc.start()
                .await
                .expect("収集対象 0 件は「エラー」ではない（Ok が返る）"),
        );
        assert_eq!(state, CollectorState::NoTargets { exclusions: vec![] });
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] }
        );
        // 「走っていない」ことが読み出し側からも分かる（空に潰さない）。
        assert!(statuses(&svc).await.is_none());
        assert!(svc.current_values().is_none());
    }

    /// #406 レビュー P2: **接続とグループは有効なのに、タグが 1 本も
    /// 登録されていない**構成。`build_config` はタグが空の有効グループも計画に
    /// 残す（`GroupPlan` の `tags`/`requests` が空になるだけ）ので
    /// `group_count() == 1` / `tag_count() == 0` になり、`group_count` で
    /// 判定していた頃は **`Running { groups: 1, tags: 0 }` になって PLC へ
    /// 繋ぎに行き、tstore まで開いていた**。収集する物は 1 つも無い。
    ///
    /// 反証（回帰の検出）: 判定を `config.group_count() == 0` に戻すと
    /// `NoTargets` ではなく `Running { groups: 1, tags: 0 }` が返り、
    /// [`statuses`] も `Some` になるのでこのテストは落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_enabled_group_with_no_tag_at_all_is_no_targets() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_enabled_group(&pool).await;

        let state = settled(svc.start().await.expect("有効タグ 0 件はエラーではない"));
        assert_eq!(state, CollectorState::NoTargets { exclusions: vec![] });
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] }
        );
        // **収集エンジンを起動していない** = PLC へ繋ぎにも行っていない。
        assert!(
            statuses(&svc).await.is_none(),
            "収集対象が無いのにエンジンが立っている"
        );
        assert!(svc.current_values().is_none());
    }

    /// 同上の、**タグは登録されているが全部無効**な場合。`build_config` は
    /// 無効タグを落とすので、レジストリに行はあっても計画のタグは 0 件になる。
    ///
    /// 反証（回帰の検出）: 上と同じ - `group_count()` 判定に戻すと
    /// `Running { groups: 1, tags: 0 }` になって落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_enabled_group_whose_tags_are_all_disabled_is_no_targets() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_tag(&pool, group_id, "40001", false).await;

        let state = settled(svc.start().await.expect("有効タグ 0 件はエラーではない"));
        assert_eq!(state, CollectorState::NoTargets { exclusions: vec![] });
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] }
        );
        assert!(
            statuses(&svc).await.is_none(),
            "収集対象が無いのにエンジンが立っている"
        );
        assert!(svc.current_values().is_none());
    }

    /// 停止中に `stop()` を呼んでも壊れない（冪等）。あわせて、**`stop()` が
    /// 直前の理由（ここでは `NoTargets`）を握り潰さない**ことも固定する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_is_idempotent_and_keeps_the_previous_reason() {
        let dir = TempDir::new();
        let (_pool, svc) = service(&dir).await;

        assert_eq!(
            settled(svc.stop().await.expect("停止中の stop")),
            CollectorState::Stopped
        );
        assert_eq!(svc.state(), CollectorState::Stopped);

        svc.start().await.expect("start");
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] }
        );

        // 走っていないので「何もしない」= NoTargets のまま。
        assert_eq!(
            settled(svc.stop().await.expect("走っていない stop")),
            CollectorState::NoTargets { exclusions: vec![] }
        );
        assert_eq!(
            settled(svc.stop().await.expect("2 回目の stop")),
            CollectorState::NoTargets { exclusions: vec![] }
        );
    }

    /// `start()` に失敗したら**理由が状態に残る**。`data.dir` の場所に
    /// **ファイル**を置いて、tstore の書き手を開けなくする（#414 段階2 で
    /// 解釈できないアドレスは「そのタグだけ外す」になり、起動の失敗では
    /// なくなったので、失敗はこちらで作る）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_start_keeps_its_reason_in_the_state() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        block_data_dir(&dir);

        let err = svc.start().await.expect_err("構成が組み立てられない");
        let message = err.to_string();

        match svc.state() {
            CollectorState::StartFailed { reason } => {
                assert!(
                    !reason.trim().is_empty(),
                    "理由が空になっている: {reason:?}"
                );
                assert!(
                    message.contains(&reason) || reason.contains("収集設定エラー"),
                    "状態の理由と返ったエラーが食い違っている: state={reason:?} err={message:?}"
                );
            }
            other => panic!("StartFailed を期待したが {other:?}"),
        }
        assert!(statuses(&svc).await.is_none());
    }

    // --- #414 段階2: 開始時に不正な設定だけを外す ----------------------------

    /// 状態が持つ「読んでいるタグのキー」（`Running` 以外は空）。ID を事前に
    /// 知らない比較で、件数 `tags` との一致だけは別に確かめる。
    fn keys_of(state: &CollectorState) -> Vec<String> {
        match state {
            CollectorState::Running { tag_keys, tags, .. } => {
                assert_eq!(tag_keys.len(), *tags, "tag_keys の件数は tags と同じ");
                tag_keys.clone()
            }
            _ => Vec::new(),
        }
    }

    /// 期待する除外 1 件（タグのアドレスが読めない）。
    fn invalid_address_exclusion(tag_id: i64, name: &str, address: &str) -> ExclusionView {
        ExclusionView {
            unit: ExclusionUnitView::Tag,
            id: tag_id,
            key: format!("tag:{tag_id}"),
            name: name.to_string(),
            reason: "invalidAddress",
            // 計画はドライバの `parse_address` で読むので、理由はドライバの文言。
            message: format!(
                "このドライバのアドレスとして解釈できません。{address:?} は Modbus の参照番号（例: 40001, 40001.3）として読めません"
            ),
        }
    }

    /// **段階2 の本体**: 不正なタグが 1 本あっても、残りは `Running` で
    /// 動き、外したタグは状態（内部・公開の両方）の一覧と現在値
    /// （`invalid`）に出る。停止すると一覧も消える。
    ///
    /// 反証（回帰の検出）: `Lifecycle::start` を厳格版
    /// （`build_config_from`）に戻すと `start()` が `Err` になり、ここの
    /// `expect` で落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broken_tag_is_left_out_and_the_rest_keeps_running() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        let good = seed_named_tag(&pool, group_id, "good", "40001").await;
        let bad = seed_named_tag(&pool, group_id, "legacy", "D3000").await;
        let expected = vec![invalid_address_exclusion(bad, "legacy", "D3000")];

        let state = settled(
            svc.start()
                .await
                .expect("不正なタグ 1 本で起動は失敗しない"),
        );
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: expected.clone(),
                tag_keys: vec![format!("tag:{good}")],
            }
        );
        assert_eq!(
            svc.state_view(),
            CollectorStateView::Running {
                groups: 1,
                tags: 1,
                exclusions: expected,
                tag_keys: vec![format!("tag:{good}")],
            }
        );

        // 現在値: 外したタグは `invalid`（値も時刻も無い）。正常なタグは
        // 偽クライアントの値が届く。
        let values = svc.values();
        let data = values.data().expect("走っているので Ready");
        assert_eq!(
            data.get(&format!("tag:{bad}")),
            Some(&CurrentSampleView::invalid())
        );
        wait_for_good_value(&svc, &format!("tag:{good}")).await;

        svc.stop().await.expect("stop");
        assert_eq!(svc.state(), CollectorState::Stopped);
        assert_eq!(svc.values(), Readout::NotRunning);
    }

    /// 正常なタグの現在値が `good` になるまで待つ（偽クライアントは即答する
    /// ので、最初の周期で届く。実時間の固定待ちはしない - 条件をポーリングし、
    /// 上限を超えたら落とす）。
    async fn wait_for_good_value(svc: &CollectorService, key: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(sample) = svc.values().data().and_then(|data| data.get(key).copied()) {
                if sample.quality == QualityView::Good {
                    assert!(sample.value.is_some());
                    assert!(sample.ptime_ms.is_some());
                    return;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{key} の現在値が good にならない: {:?}",
                svc.values()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 有効なタグが**全部**外れたら `NoTargets`（`StartFailed` ではない）で、
    /// 外した一覧を持つ。エンジンは立てない。
    ///
    /// 反証: `tag_count() == 0` の分岐で一覧を捨てる（`exclusions: vec![]`）
    /// と、最初の `assert_eq!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn when_every_tag_is_left_out_it_is_no_targets_with_the_list() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        let bad = seed_named_tag(&pool, group_id, "legacy", "D3000").await;

        let state = settled(svc.start().await.expect("全部外れても失敗ではない"));
        assert_eq!(
            state,
            CollectorState::NoTargets {
                exclusions: vec![invalid_address_exclusion(bad, "legacy", "D3000")],
            }
        );
        assert!(statuses(&svc).await.is_none(), "エンジンを立てていない");
        assert_eq!(svc.values(), Readout::NotRunning);
    }

    /// **古い一覧を新しい判定として出さない**: 直してから再起動すると、
    /// 前回の一覧は残らない。逆に、走っている間に直しただけ（再起動前）
    /// なら、走っている構成の一覧のまま（状態は走っている構成を写す）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restarting_after_a_fix_drops_the_previous_exclusions() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_named_tag(&pool, group_id, "good", "40001").await;
        let bad = seed_named_tag(&pool, group_id, "legacy", "D3000").await;

        svc.start().await.expect("start");
        sqlx::query("UPDATE tags SET address = '40002' WHERE id = ?")
            .bind(bad)
            .execute(&pool)
            .await
            .expect("fix the tag");
        match svc.state() {
            CollectorState::Running { exclusions, .. } => assert_eq!(exclusions.len(), 1),
            other => panic!("Running を期待したが {other:?}"),
        }

        let state = settled(svc.restart().await.expect("restart"));
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 2,
                exclusions: vec![],
                tag_keys: keys_of(&state),
            }
        );
        let values = svc.values();
        assert!(
            values
                .data()
                .expect("Ready")
                .values()
                .all(|sample| sample.quality != QualityView::Invalid),
            "直したタグが invalid のまま残っている: {values:?}"
        );
        svc.stop().await.expect("stop");
    }

    /// **失敗経路で一覧と状態が食い違わない**: 除外ありで走っていた収集を
    /// 再起動し、tstore が開けずに失敗したら、状態は `StartFailed` で、
    /// 前回の一覧も現在値（`invalid` を含む）も残らない。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_restart_leaves_no_stale_exclusions() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_named_tag(&pool, group_id, "good", "40001").await;
        seed_named_tag(&pool, group_id, "legacy", "D3000").await;

        svc.start().await.expect("start");
        assert!(matches!(
            svc.state(),
            CollectorState::Running { ref exclusions, .. } if exclusions.len() == 1
        ));
        svc.stop().await.expect("stop");
        block_data_dir(&dir);

        svc.restart()
            .await
            .expect_err("tstore が開けないので失敗する");
        assert!(matches!(svc.state(), CollectorState::StartFailed { .. }));
        assert_eq!(svc.state_view(), CollectorStateView::StartFailed);
        assert_eq!(svc.values(), Readout::NotRunning);
    }

    /// 停止すると書き手が**閉じられる**（`TsWriter::close` = 接続プールの close）。
    /// 保持期間の削除のために公開している書き手への参照が強いと、`Collector::stop`
    /// は「共有されている」と見て flush だけで済ませ、プールが閉じられない
    /// （Windows ではデータディレクトリが消せなくなる。#538 の CI で
    /// `a_failed_restart_leaves_no_stale_exclusions` が OS error 32 で落ちた）。
    /// 停止後に書き手が誰からも掴まれていないこと、ディレクトリがすぐ消せる
    /// ことで確かめる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_closes_the_writer_even_though_prune_can_reach_it() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_named_tag(&pool, group_id, "good", "40001").await;
        svc.start().await.expect("start");
        let weak = svc
            .inner
            .ctx
            .writer()
            .expect("running publishes the writer");
        assert!(weak.upgrade().is_some());

        svc.stop().await.expect("stop");
        assert!(weak.upgrade().is_none(), "停止後に書き手が残っていない");
        assert!(svc.inner.ctx.writer().is_none());
        std::fs::remove_dir_all(dir.path().join("data"))
            .expect("プールが閉じられていれば、すぐ消せる");
    }

    /// 走っている間の削除は書き手を通して古いファイルを消し、そのあとの停止も
    /// 書き手を閉じられる（削除が書き手を掴んだまま残らない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prune_while_running_deletes_old_files_and_does_not_defeat_close() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_named_tag(&pool, group_id, "good", "40001").await;
        svc.start().await.expect("start");
        let old = dir.path().join("data").join("20200101-001.sqlite3");
        std::fs::write(&old, b"").unwrap();
        let clock = SystemClock;
        let today = banto_tstore::LocalDate::from_epoch_ms(clock.now_ms(), clock.utc_offset_ms());

        let report = svc
            .prune_data_files_checked(7, today, |_| async { true })
            .await
            .expect("prune");
        assert_eq!(report.deleted, vec![old.clone()]);
        assert!(!old.exists());
        assert_eq!(
            banto_tstore::list_data_files(&dir.path().join("data"))
                .unwrap()
                .len(),
            1,
            "開いている今日のファイルは残る"
        );

        let weak = svc.inner.ctx.writer().unwrap();
        svc.stop().await.expect("stop");
        assert!(weak.upgrade().is_none());
        std::fs::remove_dir_all(dir.path().join("data")).expect("close 済みなので消せる");
    }

    /// **公開する形に内部情報を載せない**（#414 段階2）: 除外ありの状態の
    /// **実際の JSON** を見て、除外 1 件の鍵が `unit`/`id`/`key`/`name`/
    /// `reason`/`message` だけであること、接続先ホストが出ないことを確かめる。
    /// 現在値の `invalid` の JSON も固定する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exclusion_view_json_carries_only_registry_facts() {
        const HOST_CANARY: &str = "chronogazer-host-canary.invalid";
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let conn = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "PLC1".to_string(),
                protocol: "modbus-tcp".to_string(),
                // `offline_factory` なので誰も dial しない。
                host: HOST_CANARY.to_string(),
                port: 502,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("create plc connection");
        let group = CollectionGroupService::new(pool.clone())
            .create(CollectionGroupInput {
                name: "G1".to_string(),
                plc_connection_id: conn.id,
                period_ms: 1000,
                enabled: true,
                default_writable: true,
                query_sql: None,
            })
            .await
            .expect("create group");
        seed_named_tag(&pool, group.id, "good", "40001").await;
        let bad = seed_named_tag(&pool, group.id, "legacy", "D3000").await;

        svc.start().await.expect("start");
        let json = serde_json::to_value(svc.state_view()).expect("serialize");
        assert_eq!(json["state"], "running");
        let exclusions = json["exclusions"].as_array().expect("exclusions");
        assert_eq!(exclusions.len(), 1);
        let mut keys: Vec<&str> = exclusions[0]
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["id", "key", "message", "name", "reason", "unit"]);
        assert_eq!(exclusions[0]["unit"], "tag");
        assert_eq!(exclusions[0]["key"], format!("tag:{bad}"));
        assert_eq!(exclusions[0]["reason"], "invalidAddress");
        assert!(
            !json.to_string().contains(HOST_CANARY),
            "接続先ホストが公開用の状態に出ている: {json}"
        );

        let values = serde_json::to_value(svc.values()).expect("serialize");
        assert_eq!(
            values["data"][format!("tag:{bad}")],
            serde_json::json!({"value": null, "ptimeMs": null, "quality": "invalid", "lastGoodMs": null})
        );
        svc.stop().await.expect("stop");
    }

    /// D-3b（PR #543 のレビュー P2）: 現在値の応答は `Readout` の形に
    /// `serverNowMs`（応答を作った時点のサーバーの時刻）を足しただけで、
    /// 走っていないときも載る。値は呼ぶ前後のシステム時刻の間に入る。
    /// `flatten` を外すと `readout` の入れ子になり 1 つ目の `assert_eq!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn values_response_adds_server_now_ms_to_the_readout_shape() {
        let dir = TempDir::new();
        let (_pool, svc) = service(&dir).await;
        let before = server_now_ms();
        let json = serde_json::to_value(svc.values_response()).expect("serialize");
        let after = server_now_ms();
        let mut keys: Vec<&str> = json
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["serverNowMs", "state"], "{json}");
        assert_eq!(json["state"], "notRunning");
        let now = json["serverNowMs"].as_i64().expect("serverNowMs is i64");
        assert!(
            before <= now && now <= after,
            "{before} <= {now} <= {after}"
        );
        // 2020 年より後（epoch 秒やマイクロ秒と取り違えていない）。
        assert!(now > 1_577_836_800_000 && now < 4_102_444_800_000, "{now}");

        let ready = ValuesResponse {
            readout: Readout::Ready {
                data: HashMap::new(),
            },
            server_now_ms: 5,
        };
        assert_eq!(
            serde_json::to_value(ready).expect("serialize"),
            serde_json::json!({"state": "ready", "data": {}, "serverNowMs": 5})
        );
    }

    /// 収集の遅れの統計: 走っていなければ `notRunning`、走っていればグループ
    /// ごとの行が開始の時点からある。停止でハンドルは取り下げる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timing_is_ready_only_while_running() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let stopped = TimingResponse {
            readout: Readout::NotRunning,
            save: None,
        };
        assert_eq!(svc.timing_response(), stopped);

        svc.start().await.expect("start");
        let timing = svc.timing_response();
        let data = timing.readout.data().expect("ready");
        assert_eq!(data.len(), 1, "{data:?}");
        let (key, view) = data.iter().next().expect("one group");
        assert!(key.starts_with("grp:"), "{key}");
        assert_eq!((view.period_ms, view.late_threshold_ms), (1000, 500));
        let json = serde_json::to_value(view).expect("serialize");
        let mut fields: Vec<&str> = json
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "connectionKey",
                "lastLateMs",
                "lastReadMs",
                "lateThresholdMs",
                "maxLateBreakdown",
                "maxLateMs",
                "maxReadMs",
                "overCount",
                "periodMs",
                "recorded",
                "skipped"
            ]
        );

        let json = serde_json::to_value(&timing).expect("serialize");
        assert_eq!(json["state"], "ready", "{json}");
        assert_eq!(json["save"]["lateThresholdMs"], 1500, "{json}");
        assert_eq!(json["save"]["droppedRows"], 0, "{json}");

        svc.stop().await.expect("stop");
        assert_eq!(svc.timing_response(), stopped);
        assert_eq!(
            serde_json::to_value(&stopped).expect("serialize"),
            serde_json::json!({ "state": "notRunning", "save": null })
        );
    }

    /// 収集の遅れの接続は動いている構成のもの: 登録だけを別の接続へ移しても、
    /// 再起動するまでは元の接続。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timing_keeps_the_running_connection_until_a_restart() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let (a,): (i64,) = sqlx::query_as("SELECT id FROM plc_connections")
            .fetch_one(&pool)
            .await
            .expect("connection a");
        let connection_key = |svc: &CollectorService| {
            let timing = svc.timing_response();
            let data = timing.readout.data().expect("ready");
            assert_eq!(data.len(), 1, "{data:?}");
            data.values()
                .next()
                .expect("one group")
                .connection_key
                .clone()
        };

        svc.start().await.expect("start");
        assert_eq!(connection_key(&svc), format!("conn:{a}"));

        let b = PlcConnectionService::new(pool.clone())
            .create(PlcConnectionInput {
                name: "PLC2".to_string(),
                protocol: "modbus-tcp".to_string(),
                host: "127.0.0.1".to_string(),
                port: 1,
                unit_id: 1,
                enabled: true,
                simulation: false,
                word_order: "low_high".to_string(),
                cpu_type: None,
                database: None,
                username: None,
                secrets: Default::default(),
                settings: None,
            })
            .await
            .expect("connection b")
            .id;
        sqlx::query("UPDATE collection_groups SET plc_connection_id = ?")
            .bind(b)
            .execute(&pool)
            .await
            .expect("move the group");
        assert_eq!(connection_key(&svc), format!("conn:{a}"));

        svc.restart().await.expect("restart");
        assert_eq!(connection_key(&svc), format!("conn:{b}"));
        svc.stop().await.expect("stop");
    }

    /// `/tags` の印（[`registry_exclusions`]）は、**収集の開始が外すものと
    /// 同じ**（同じ `build_config_lenient_from`）で、収集が走っていなくても
    /// 返る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registry_exclusions_match_what_a_start_leaves_out() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        let group_id = seed_enabled_group(&pool).await;
        seed_named_tag(&pool, group_id, "good", "40001").await;
        let bad = seed_named_tag(&pool, group_id, "legacy", "D3000").await;

        let marks = registry_exclusions(
            &PlcConnectionService::new(pool.clone()),
            &CollectionGroupService::new(pool.clone()),
            &TagService::new(pool.clone()),
            &crate::test_support::drivers(),
        )
        .await
        .expect("registry_exclusions");
        assert_eq!(
            marks,
            vec![invalid_address_exclusion(bad, "legacy", "D3000")]
        );
        assert_eq!(svc.state(), CollectorState::Stopped, "走っていなくても返る");

        match settled(svc.start().await.expect("start")) {
            CollectorState::Running { exclusions, .. } => assert_eq!(exclusions, marks),
            other => panic!("Running を期待したが {other:?}"),
        }
        svc.stop().await.expect("stop");
    }

    /// 収集対象があるときは本当に起動し、読み出しが「走っている」形になる。
    /// 二重 `start()` が 2 つ目のエンジンを立てないことも同時に固定する。
    ///
    /// **数え方**: 接続ごとの `ConnectionStatus` は接続タスクが**自分の
    /// タイミングで**書き込むので、起動直後の件数を数えるのは時間に依存する
    /// （それを待つのは「実時間待ちのテスト」になる）。代わりに
    /// `collection_started` イベントの本数を数える - これは
    /// `Collector::start` が**戻る前に**必ず 1 回出すので、2 本目のエンジンが
    /// 立っていれば必ず 2 件になる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_twice_runs_exactly_one_engine() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let mut rx = svc.subscribe_events();

        let first = settled(svc.start().await.expect("1 回目の start"));
        assert_eq!(
            first,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&first),
            }
        );
        assert!(svc.state().is_running());
        assert!(
            statuses(&svc).await.is_some(),
            "走っているので Some（`None` = 走っていない、と読み分けられる）"
        );
        assert!(svc.current_values().is_some());

        let second = settled(svc.start().await.expect("2 回目の start"));
        assert_eq!(second, first, "二重起動はせず、同じ状態を返す");
        assert_eq!(
            count_kind(&mut rx, banto_collect::EventKind::CollectionStarted),
            1,
            "2 回目の start がもう 1 つエンジンを立てていない"
        );

        svc.stop().await.expect("stop");
        assert_eq!(svc.state(), CollectorState::Stopped);
        assert!(statuses(&svc).await.is_none());
    }

    /// `start` と `stop` を**同時に**投げても、ライフサイクルタスクが逐次
    /// 処理するので「半分だけ起動した」状態は残らない - 終わったあとは必ず
    /// 「走っている（`Running`）」か「止まっている（`Stopped`）」の
    /// どちらかで、しかも状態と読み出しが一致する。
    ///
    /// 実時間を待たない（`join` するだけ。`sleep` も `tokio::time` の進行も
    /// 使っていない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_and_stop_racing_leave_a_consistent_state() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;

        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        let stopper = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.stop().await })
        };
        starter.await.expect("start task").expect("start");
        stopper.await.expect("stop task").expect("stop");

        let state = svc.state();
        let running = statuses(&svc).await.is_some();
        assert_eq!(
            state.is_running(),
            running,
            "状態（{state:?}）と読み出し（走っている={running}）が食い違っている"
        );
        assert!(
            matches!(
                state,
                CollectorState::Running { .. } | CollectorState::Stopped
            ),
            "中途半端な状態が残っている: {state:?}"
        );

        // 後始末（走っていれば止める。止まっていれば何もしない）。
        svc.stop().await.expect("後始末の stop");
    }

    /// `restart()` は止めてから起動する。走っていない状態から呼んでも
    /// 単なる起動として成立し、走っている状態から呼ぶと**止めてから**
    /// 立て直す（= 前のエンジンが残らない）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restart_stops_the_old_engine_before_starting_a_new_one() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let mut rx = svc.subscribe_events();

        // 走っていない状態からの restart = ただの起動（停止は何もしない）。
        let state = settled(svc.restart().await.expect("restart"));
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&state),
            }
        );

        let again = settled(svc.restart().await.expect("2 回目の restart"));
        assert_eq!(
            again,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&again),
            }
        );

        let events = drain(&mut rx);
        assert_eq!(
            kind_count(&events, banto_collect::EventKind::CollectionStarted),
            2,
            "restart 2 回で起動は 2 回: {events:?}"
        );
        assert_eq!(
            kind_count(&events, banto_collect::EventKind::CollectionStopped),
            1,
            "2 回目の restart は古いエンジンを確かに止めてから立て直した: {events:?}"
        );

        svc.stop().await.expect("stop");
    }

    // --- 停止の途中キャンセル（#406 レビュー P2） ------------------------

    /// **この修正の一番大事な受入条件**: `stop()` の呼び出し側が
    /// 停止処理の途中で消えても、**停止は実体まで完了し、状態と食い違わない**。
    ///
    /// 旧実装（サービス側で `AsyncMutex<Option<Collector>>` を `take()` して
    /// から `collector.stop().await`）では、この瞬間にキャンセルされると
    /// `collector = None` / 状態 = `Running` のまま**永久に**固定され、
    /// もう一度 `stop()` を呼んでも「走っていない」分岐に落ちて直せなかった。
    /// さらに接続タスクの join も最終 flush も行われないままだった。
    ///
    /// 実時間は待たない（ゲートは [`Notify`]、完了待ちは読み出しのキュー）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_stop_still_finishes_the_stop() {
        let dir = TempDir::new();
        let (pool, svc, gate) = gated_service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let mut rx = svc.subscribe_events();

        svc.start().await.expect("start");
        // 接続タスクが `Connected` になるまで待つ。そこまで行かないと
        // graceful exit が `disconnect` を通らず、ゲートに入らない。
        wait_for(&mut rx, banto_collect::EventKind::PlcConnected).await;

        let stopper = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.stop().await })
        };
        // 「停止が実体の停止の途中まで進んだ」ことを確かめてから切る
        // （切るのが早すぎると、そもそも何も始まっていない）。
        gate.wait_entered().await;
        stopper.abort();
        assert!(
            stopper.await.unwrap_err().is_cancelled(),
            "呼び出し側は確かにキャンセルされた"
        );

        gate.release();

        // 読み出しはライフサイクルタスクのキューを通るので、**飛行中の停止が
        // 終わってから**返る - sleep で待つ必要がない。
        assert!(
            statuses(&svc).await.is_none(),
            "キャンセル後も停止は実体まで完了している"
        );
        assert!(svc.current_values().is_none());
        assert_eq!(
            svc.state(),
            CollectorState::Stopped,
            "状態と実体が一致している"
        );

        let kinds = drain(&mut rx);
        assert!(
            kinds.contains(&banto_collect::EventKind::CollectionStopped),
            "最終 flush まで進んだ（`collection_stopped` は stop の最後に出る）: {kinds:?}"
        );

        // キャンセルの後にもう一度呼んでも壊れない（冪等のまま）。
        assert_eq!(
            settled(svc.stop().await.expect("キャンセル後の stop")),
            CollectorState::Stopped
        );
    }

    /// キャンセルされた `stop()` の**後に投げた `start()` は、その停止が
    /// 完了するまで進まない**（オーナー指定）。
    ///
    /// 証拠はイベントの順序: `collection_stopped` は旧エンジンの最終 flush の
    /// **後**に出るので、2 本目の `collection_started` がその後ろに来ていれば、
    /// 新しい起動は確かに前の停止の完了を待っている。
    ///
    /// `start` の依頼を**キューに積んでからゲートを開ける**ために、ここだけ
    /// 内部の [`Command`] を直接送っている（`svc.start()` を別タスクで
    /// 走らせる書き方だと、依頼が積まれる前にゲートを開けてしまう競争になり、
    /// テストが「たまたま順番どおり」でも通ってしまう）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_queued_after_a_cancelled_stop_waits_for_it() {
        let dir = TempDir::new();
        let (pool, svc, gate) = gated_service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let mut rx = svc.subscribe_events();

        svc.start().await.expect("start");
        wait_for(&mut rx, banto_collect::EventKind::PlcConnected).await;

        let stopper = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.stop().await })
        };
        gate.wait_entered().await;
        stopper.abort();
        let _ = stopper.await;

        // 停止はまだゲートの中。ここで start をキューへ積む。
        let (reply_tx, reply_rx) = oneshot::channel();
        svc.commands()
            .send(Command::Start(
                reply_tx,
                svc.admit_start().expect("開始を受け付ける"),
            ))
            .await
            .map_err(|_| ())
            .expect("start をキューに積む");
        gate.release();
        let state = reply_rx
            .await
            .expect("start の応答")
            .expect("キャンセル後の start");
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&state),
            }
        );

        let kinds = drain(&mut rx);
        let stopped = kinds
            .iter()
            .position(|k| *k == banto_collect::EventKind::CollectionStopped)
            .unwrap_or_else(|| panic!("前の停止が完了していない: {kinds:?}"));
        let started = kinds
            .iter()
            .position(|k| *k == banto_collect::EventKind::CollectionStarted)
            .unwrap_or_else(|| panic!("新しい起動が見当たらない: {kinds:?}"));
        assert!(
            stopped < started,
            "新しい start が、前の stop の完了を待たずに進んだ: {kinds:?}"
        );

        svc.stop().await.expect("後始末の stop");
    }

    /// `subscribe_events()` は start/stop をまたいで生き続ける
    /// （`EventSink` を `Collector` ではなくサービスが持っているため）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_event_subscription_survives_start_and_stop() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;

        let mut rx = svc.subscribe_events();
        svc.start().await.expect("start");
        svc.stop().await.expect("stop");

        let kinds = drain(&mut rx);
        assert!(
            kinds.contains(&banto_collect::EventKind::CollectionStarted),
            "購読は start 前に取ったので collection_started が届く: {kinds:?}"
        );
        assert!(
            kinds.contains(&banto_collect::EventKind::CollectionStopped),
            "同じ受信ハンドルで stop も見える: {kinds:?}"
        );
    }

    // --- 無応答への上限と `Starting`（C-2） -------------------------------

    /// 測れなかった PC の見張りは、キーを省かず `null` で出る。
    #[test]
    fn an_unmeasured_pc_watch_is_null_in_the_timing_response() {
        let why = LateBreakdownView::from(banto_collect::LateBreakdown::default());
        let json = serde_json::to_value(why).expect("serialize");
        assert_eq!(json.get("pcStallMs"), Some(&serde_json::Value::Null));
    }

    /// **C-2 の一番大事な受入条件**: 起動が解決しないとき、呼び出し側は
    /// [`COLLECT_OPERATION_TIMEOUT`] で**待つのをやめる**が、
    ///
    /// * それは**失敗ではない**（`Err` にならず `pending` が立つ）、
    /// * 状態は [`CollectorState::Starting`] のままで **`Stopped` と嘘を
    ///   つかない**、
    /// * **その後タスク側が完了すると状態が追いつく**。
    ///
    /// 実時間は 1 ミリ秒も待たない: 起動は [`StartGate`] で止め、上限は
    /// [`tokio::time::pause`] の仮想時計が自動で進めて消費する。
    ///
    /// **時計を止めるのは足場を組み終えてから**（`start_paused = true` では
    /// ない）。sqlx の接続確立は別スレッドで進むので、仮想時計のままだと
    /// ランタイムがアイドルになった瞬間に時間が飛び、プールの取得上限
    /// （30 秒）が**接続が返る前に**切れて `init_db_memory` 自体が失敗する。
    ///
    /// 反証（回帰の検出）: `Lifecycle::start` の `set_state(Starting)` を
    /// 消すと、打ち切り時点の状態が `Stopped` のままになって 2 番目の
    /// `assert_eq!` が落ちる。`CollectorService::lifecycle` の
    /// `tokio::time::timeout` を外すと、`starter` が永久に返らずテストが
    /// 終わらない（= 上限が効いていないことがそのまま現れる）。
    ///
    /// 上限を消費し終えたら**時計を実時間へ戻す**。戻さずに仮想時計のまま
    /// 進めると、アイドルのたびに時間が飛んで sqlx のプール保守が
    /// 「10 分アイドル」の接続を刈り、`sqlite::memory:` の DB ごと消えてしまう。
    #[tokio::test]
    async fn an_unresponsive_start_is_abandoned_not_failed_and_the_state_catches_up() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        let gate = Arc::new(StartGate::default());
        let svc = CollectorService::new_for_test_gated(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
            gate.clone(),
        );

        tokio::time::pause();

        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        // 起動が「`Starting` を立てた直後」まで来たことを確かめてから待つ
        // （来る前に上限が過ぎると、テストは通っても何も確かめていない）。
        gate.entered.notified().await;
        assert_eq!(
            svc.state(),
            CollectorState::Starting,
            "tstore を開く前に「起動中」が立っていない"
        );

        let outcome = starter
            .await
            .expect("start task")
            .expect("打ち切りは `Err` にしない");
        assert!(
            outcome.pending,
            "上限で待つのをやめたことが呼び出し側に伝わっていない: {outcome:?}"
        );
        assert_eq!(
            outcome.status,
            CollectorState::Starting,
            "打ち切った時点の状態を載せていない"
        );
        assert_eq!(
            svc.state(),
            CollectorState::Starting,
            "打ち切っただけなのに「止まっている」と嘘をついている"
        );

        tokio::time::resume();

        // タスク側の起動処理はまだ続いている。開けてやると、状態が追いつく。
        gate.release.notify_one();
        assert!(
            statuses(&svc).await.is_none(),
            "収集対象が無い構成なのでエンジンは立たない"
        );
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] },
            "タスク側が決着した後も `Starting` のまま取り残されている"
        );
    }

    // --- 未受付を「受付済み」と言わない（#407 レビュー P2-1） --------------

    /// **#407 レビュー P2-1 の受入条件**: **キューに入れられなかった操作は
    /// 「受付済み（`pending: true`）」で返らない**。
    ///
    /// オーナー指定の再現手順をそのまま組む:
    ///
    /// 1. 収集対象がある状態で起動を [`StartGate`] で止める（ライフサイクル
    ///    タスクはこの 1 件を処理中のまま動かない）、
    /// 2. キューを [`COMMAND_QUEUE_DEPTH`] 件で満杯にする、
    /// 3. その状態で `stop()` を呼び、投入を打ち切らせる。
    ///
    /// 旧実装（上限 1 本で投入ごと包む）は、ここで `Ok(pending: true)` を
    /// 返していた。**停止コマンドはどこにも送られていないのに**「後から必ず
    /// 実行される」と言い、REST / Tauri はそれを `result: "ok"` で監査に
    /// 残していた。手順 4 がその実害（**収集が動き続ける**）を固定する。
    ///
    /// 実時間は 1 ミリ秒も待たない: ゲートは [`Notify`]、投入の上限は
    /// [`tokio::time::pause`] の仮想時計が自動で進めて消費する。**時計を
    /// 止めるのは足場を組み終えてから**（理由は 1 つ上のテストの doc と同じ -
    /// sqlx のプールが巻き添えになる）。
    ///
    /// 反証（回帰の検出）: [`CollectorService::lifecycle`] の投入を
    /// `send_timeout` から無期限の `send().await` に戻し、上限 1 本
    /// （`timeout(COLLECT_OPERATION_TIMEOUT, ..)`）で投入ごと包むと、
    /// `stop()` が `Err` ではなく `Ok(pending: true)` を返すので
    /// `expect_err` が落ちる。
    #[tokio::test]
    async fn an_operation_that_never_reached_the_queue_is_refused_not_called_pending() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        seed_one_tag(&pool, "40001").await;
        let gate = Arc::new(StartGate::default());
        let svc = CollectorService::new_for_test_gated(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
            gate.clone(),
        );

        // 1. 起動を止める。タスクはこの 1 件を抱えたまま先へ進まない。
        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        gate.entered.notified().await;

        // 2. **操作用**キューを満杯にする。#408 で読み取りを別のチャネルへ
        //    移したので、ここは操作コマンドで埋めるしかない（そしてそれが
        //    正しい - 操作用キューを埋められるのは操作だけ、が #408 の直しの
        //    中身そのもの）。**`Start` を使う**: ゲートが開いた後に順に
        //    処理されるが、`start` は既に走っていれば何もしない（冪等）ので、
        //    手順 4 の「収集が動き続けている」を汚さない。
        let mut fillers = Vec::new();
        loop {
            let (reply_tx, reply_rx) = oneshot::channel();
            match svc.commands().try_send(Command::Start(
                reply_tx,
                svc.admit_start().expect("開始を受け付ける"),
            )) {
                Ok(()) => fillers.push(reply_rx),
                Err(mpsc::error::TrySendError::Full(_)) => break,
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    panic!("前提が崩れている: ライフサイクルタスクが居ない")
                }
            }
        }
        assert_eq!(
            fillers.len(),
            COMMAND_QUEUE_DEPTH,
            "キューが満杯になっていない（この後の stop が普通に入ってしまう）"
        );

        // 3. この状態の `stop()`。**未受付が明示される**こと。
        tokio::time::pause();
        let err = svc
            .stop()
            .await
            .expect_err("キューに入れられなかった操作を `Ok` で返している");
        tokio::time::resume();
        assert_eq!(
            err.to_string(),
            ENQUEUE_BUSY_MESSAGE,
            "「混雑で未受付」が「内部タスクが停止」と読み分けられない: {err}"
        );

        // 4. ゲートを開けると起動は完了する。**停止はどこにも届いていない**
        //    ので収集は走り続けている - 「受付済み」と嘘をついていたときに
        //    起きていた実害そのもの。
        gate.release.notify_one();
        let started = starter.await.expect("start task").expect("start");
        assert_eq!(
            started.status,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&started.status),
            }
        );
        assert!(
            svc.state().is_running(),
            "受け付けていない `stop()` が実行されたことになっている: {:?}",
            svc.state()
        );
        assert!(
            statuses(&svc).await.is_some(),
            "収集は動き続けているはず（未受付の stop は実行されない）"
        );

        svc.stop().await.expect("後始末の stop");
    }

    // --- 閲覧のポーリングが操作の受付を塞がない（#408 レビュー P2-1） ------

    /// **#408 レビュー P2-1 の受入条件**: **接続状態のポーリングを何回
    /// 打ち切らせても、その後の `stop()` が「滞留を理由に未受付」に
    /// ならない**。
    ///
    /// オーナー指定の再現手順:
    ///
    /// 1. 収集対象がある状態で起動を [`StartGate`] で止める（ライフサイクル
    ///    タスクはこの 1 件を抱えたまま動かない = キュー経由の読み取りは
    ///    1 件も捌けない）、
    /// 2. その状態で [`CollectorService::connections`] を
    ///    [`COMMAND_QUEUE_DEPTH`] 回（= 操作用キューを埋めるのに十分な回数）
    ///    呼び、全部打ち切らせる、
    /// 3. **その後の `stop()` が受け付けられる**こと。
    ///
    /// **確かめているのは「停止処理が即座に完了すること」ではなく、
    /// 「停止要求を受け付けられること」**（起動はゲートの中なので、停止が
    /// 実際に走るのはその後）。だから `Ok` であれば十分で、
    /// [`CollectOutcome::pending`] が立っているのは正しい - 依頼はタスク側に
    /// 確かに届いており、[`ENQUEUE_BUSY_MESSAGE`] の `Err`（＝**どこにも
    /// 届いていない**）とは意味が違う。
    ///
    /// 実時間は 1 ミリ秒も待たない: ゲートは [`Notify`]、2 つの上限は
    /// [`tokio::time::pause`] の仮想時計が自動で進めて消費する。**時計を
    /// 止めるのは足場を組み終えてから**（理由は他の 2 本と同じ - sqlx の
    /// プールが巻き添えになる）。
    ///
    /// 反証（回帰の検出）: 読み取りを操作用キューへ戻す
    /// （[`CollectorService::connection_status`] を
    /// `self.commands().send(..)` に書き換える）と、手順 2 で操作用キューが
    /// [`COMMAND_QUEUE_DEPTH`] 件の**既に答えを返した読み取り**で埋まり、
    /// 手順 3 の `stop()` が [`ENQUEUE_BUSY_MESSAGE`] の `Err` になるので
    /// `expect` が落ちる。
    #[tokio::test]
    async fn polling_connections_never_keeps_a_stop_from_being_accepted() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        seed_one_tag(&pool, "40001").await;
        let gate = Arc::new(StartGate::default());
        let svc = CollectorService::new_for_test_gated(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
            gate.clone(),
        );
        let mut rx = svc.subscribe_events();

        // 1. 起動を止める。タスクはこの 1 件を抱えたまま先へ進まない。
        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        gate.entered.notified().await;

        tokio::time::pause();

        // 2. 閲覧（viewer でもできる）のポーリング。**全部「読めなかった」**
        //    で畳まれる - 走っていないのでも 0 件なのでもない。
        for round in 1..=COMMAND_QUEUE_DEPTH {
            let connections = svc.connections().await;
            assert_eq!(
                connections,
                Readout::Unavailable,
                "{round} 回目のポーリングが「読めなかった」以外になっている: {connections:?}"
            );
        }

        // 3. **その後の停止要求**。混雑を理由に突き返されないこと。
        let outcome = svc
            .stop()
            .await
            .expect("閲覧のポーリングが操作の受付を塞いでいる（未受付で返った）");
        assert!(
            outcome.pending,
            "起動がゲートの中なので、停止はまだ終わっていないはず: {outcome:?}"
        );

        tokio::time::resume();

        // 受け付けた停止は、起動の完了後に**実行される**（`pending` の約束）。
        // 実時間は待たず、収集エンジンが出す停止イベントで待ち合わせる。
        gate.release.notify_one();
        starter.await.expect("start task").expect("start");
        wait_for(&mut rx, banto_collect::EventKind::CollectionStopped).await;
        assert_eq!(
            svc.state(),
            CollectorState::Stopped,
            "受け付けた停止が実行されていない"
        );
    }

    /// **#408 レビュー（オーナー判断）の受入条件**: ライフサイクルタスクが
    /// 居ない（チャネルが閉じた）状態の読み取りは **「読めなかった」**
    /// であって、**「走っていない」ではない**。
    ///
    /// 足場は「タスクが panic した直後」の観測を作る
    /// （[`CollectorService::new_for_test_without_lifecycle_task`]）。葉には
    /// **`Running` を公開したまま**にしておく - タスクが消えても葉は最後に
    /// 公開された状態を返し続けるので、これが実際に起こる姿。
    ///
    /// ここで `NotRunning` と答えると**二重に嘘になる**（このモジュールの doc
    /// 「タスクが居ないことを「走っていない」と答えない」）:
    ///
    /// 1. 同じ画面に「状態: 動作中」（[`CollectorService::state_view`]）と
    ///    「接続状態: 走っていません」が並ぶ、
    /// 2. [`Collector`] に `Drop` が無く、接続タスクは止まらないので、
    ///    **収集は実際には続いている公算が大きい**。
    ///
    /// 反証（回帰の検出）: [`CollectorService::connection_status`] の
    /// `TrySendError::Closed` 分岐を `Readout::NotRunning` に戻すと、
    /// 2 つ目の `assert_eq!` が落ちる。
    #[tokio::test]
    async fn a_read_with_no_lifecycle_task_says_unreadable_not_not_running() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        let svc = CollectorService::new_for_test_without_lifecycle_task(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
        );
        // タスクが消える直前に公開されていた状態。葉はこれを返し続ける。
        svc.inner.ctx.publish(
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: vec![],
            },
            None,
        );

        assert_eq!(
            svc.state_view(),
            CollectorStateView::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: vec![],
            },
            "葉は最後に公開された状態を返し続けるはず（前提）"
        );

        let connections = svc.connections().await;
        assert_eq!(
            connections,
            Readout::Unavailable,
            "タスクが居ないことを「走っていません」と言い切っている（状態表示と食い違い、\
             かつ接続タスクは止まっていない）: {connections:?}"
        );
        assert_ne!(
            connections.as_str(),
            "notRunning",
            "「判定できなかった」を「止まっている」側へ倒している"
        );
    }

    /// 普段の（混んでいない）経路では、投入用の上限を足しても**何も
    /// 変わらない** - 3 つの操作とも `pending` にならずに決着する。
    /// 上の 1 本だけだと「常にエラーを返す実装」でも通ってしまうので、
    /// その反対側を押さえる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_uncongested_operation_is_still_accepted_and_settles() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;

        let state = settled(svc.start().await.expect("start"));
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                tag_keys: keys_of(&state),
                exclusions: vec![]
            }
        );
        let state = settled(svc.restart().await.expect("restart"));
        assert_eq!(
            state,
            CollectorState::Running {
                groups: 1,
                tags: 1,
                tag_keys: keys_of(&state),
                exclusions: vec![]
            }
        );
        assert_eq!(
            settled(svc.stop().await.expect("stop")),
            CollectorState::Stopped
        );
    }

    // --- 公開用の状態（#407 レビュー P2-2） -------------------------------

    /// 公開用の型は**5 つの状態を同じ綴りで保ったまま、理由だけ落とす**。
    ///
    /// 綴りは [`CollectorState::as_str`]（＝監査の `collectState`）と
    /// 一致していること - 画面で見た値と監査で見た値が食い違わないための
    /// 前提で、公開用の型を足したことでそこが崩れていないかをここで固定する。
    ///
    /// 反証（回帰の検出）: [`CollectorStateView::StartFailed`] に
    /// `reason` を持たせて [`From`] で詰め直すと、`reason` の
    /// `assert!` が落ちる。
    #[test]
    fn the_public_state_view_keeps_every_state_but_drops_the_reason() {
        let marker = "CHRONOGAZER-LEAK-CANARY";
        let cases = [
            CollectorState::Stopped,
            CollectorState::Starting,
            CollectorState::Running {
                groups: 2,
                tags: 10,
                exclusions: vec![],
                tag_keys: vec![],
            },
            CollectorState::NoTargets { exclusions: vec![] },
            CollectorState::StartFailed {
                reason: format!("収集設定エラー: {marker} が開けません"),
            },
        ];

        for state in cases {
            let json = serde_json::to_value(CollectorStateView::from(&state)).expect("serialize");
            assert_eq!(
                json["state"],
                state.as_str(),
                "公開用の綴りが内部の状態（＝監査の綴り）と食い違っている: {state:?}"
            );
            assert!(
                json.get("reason").is_none(),
                "公開用の形に `reason` が残っている: {json}"
            );
            assert!(
                !json.to_string().contains(marker),
                "理由の中身が公開用の形に漏れている: {json}"
            );
        }

        // 件数は落とさない（監視画面の基本情報）。
        let running = serde_json::to_value(CollectorStateView::from(&CollectorState::Running {
            groups: 2,
            tags: 10,
            exclusions: vec![],
            tag_keys: vec!["tag:1".to_string(), "tag:2".to_string()],
        }))
        .expect("serialize");
        // #1198: 読んでいるタグのキーは camelCase の `tagKeys` で公開する。
        assert_eq!(running["tagKeys"], serde_json::json!(["tag:1", "tag:2"]));
        assert_eq!(running["groups"], 2);
        assert_eq!(running["tags"], 10);
    }

    // --- 起動時の自動開始（C-2） ------------------------------------------

    /// 自動開始は「収集対象があれば本当に走り出す」。`src-tauri` の
    /// `setup()` と `banto-serve` の `main()` が呼ぶのはこの 1 本だけなので、
    /// ここを押さえれば両経路の中身が同じであることも同時に決まる
    /// （呼び出し側の配線そのものは
    /// 目視確認の範囲 - どちらのエントリポイントも自動テストの外にある）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn autostart_starts_collecting_when_there_are_targets() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;

        svc.autostart().await;

        assert_eq!(
            svc.state(),
            CollectorState::Running {
                groups: 1,
                tags: 1,
                exclusions: vec![],
                tag_keys: keys_of(&svc.state()),
            }
        );
        assert!(statuses(&svc).await.is_some());

        svc.stop().await.expect("後始末の stop");
    }

    /// 自動開始は**起動を止めない**。収集対象 0 件（失敗ですらない）でも、
    /// 構成が壊れていて起動できなくても、`autostart()` は panic せずに戻り、
    /// **理由は状態に残る**。
    ///
    /// 反証（回帰の検出）: `autostart()` が `start()` の `Err` を
    /// `expect`/`?` で外へ出す実装に変えると、2 つ目のケースで panic して
    /// 落ちる（= アプリの起動が収集の失敗で止まることを意味する）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn autostart_never_stops_the_app_and_keeps_the_reason() {
        let no_targets_dir = TempDir::new();
        let (_pool, svc) = service(&no_targets_dir).await;
        svc.autostart().await;
        assert_eq!(
            svc.state(),
            CollectorState::NoTargets { exclusions: vec![] },
            "収集対象 0 件は失敗ではない"
        );

        let failing_dir = TempDir::new();
        let (pool, failing) = service(&failing_dir).await;
        seed_one_tag(&pool, "40001").await;
        block_data_dir(&failing_dir);
        failing.autostart().await;
        match failing.state() {
            CollectorState::StartFailed { reason } => {
                assert!(!reason.trim().is_empty(), "理由が空になっている");
            }
            other => panic!("StartFailed を期待したが {other:?}"),
        }
    }

    // --- C-3a: 読み出しの 3 つの口 ----------------------------------------

    /// **C-3a の一番大事な受入条件**: 現在値の読み出しは**葉から**なので、
    /// ライフサイクルタスクが遅い操作を抱えていても**待たされない**。
    /// そして**同じ瞬間**、キューを通る接続状態の読み出しは
    /// [`COLLECT_READ_TIMEOUT`] で打ち切られて「**読めなかった**」になる -
    /// 「走っていない」でも「0 件」でもなく。
    ///
    /// この 1 本の中に**対照**が入っている: 同じ時点・同じサービスで、
    /// 葉の口は即答し、キューの口は打ち切られる。現在値をキュー経由に戻すと
    /// 前者も後者と同じ結末になる（= #400 で潰した「画面が固まる」型の再発）。
    ///
    /// 実時間は 1 ミリ秒も待たない: 停止は [`StopGate`]（`Notify`）で止め、
    /// 上限は [`tokio::time::pause`] の仮想時計が自動で進めて消費する。
    /// **時計を止めるのは足場を組み終えてから**（`start_paused = true` では
    /// ない）- 理由は `an_unresponsive_start_is_abandoned_...` の doc と同じ
    /// （sqlx のプールが巻き添えになる）。current-thread ランタイム
    /// （`#[tokio::test]` の既定）なのは、仮想時計の auto-advance が
    /// そちらでしか効かないため。
    ///
    /// 反証（回帰の検出）: [`CollectorService::values`] を
    /// 「`Command::CurrentValues` をキューへ送って待つ」旧実装に戻すと、
    /// 現在値の読み出しも停止の完了まで返らなくなり、仮想時計が進んで
    /// `tokio::time::timeout` が `Elapsed` になるので最初の `expect` が落ちる。
    #[tokio::test]
    async fn reading_current_values_does_not_wait_behind_a_slow_stop_but_connections_say_unavailable(
    ) {
        let dir = TempDir::new();
        let (pool, svc, gate) = gated_service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let mut rx = svc.subscribe_events();

        svc.start().await.expect("start");
        // 接続タスクが `Connected` になるまで待つ（そこまで行かないと
        // graceful exit が `disconnect` を通らず、ゲートに入らない）。
        wait_for(&mut rx, banto_collect::EventKind::PlcConnected).await;

        // 停止を「実体の停止の途中」で止める。ライフサイクルタスクはこの
        // 1 件を抱えたまま動かない = キュー経由の読み出しは返らない。
        let stopper = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.stop().await })
        };
        gate.wait_entered().await;

        tokio::time::pause();

        // 葉からの読み出し: **待たされない**。
        let values = tokio::time::timeout(COLLECT_READ_TIMEOUT * 10, async { svc.values() })
            .await
            .expect("現在値の読み出しが（キューを通って）待たされた");
        assert_eq!(
            values.as_str(),
            "ready",
            "停止が完了するまでは現在値が読めるはず（取り下げは停止の完了後）: {values:?}"
        );

        // **同じ瞬間**のキュー経由の読み出し: 打ち切られて「読めなかった」。
        let connections = svc.connections().await;
        assert_eq!(
            connections,
            Readout::Unavailable,
            "打ち切りを「走っていない」や「0 件」に潰している: {connections:?}"
        );

        tokio::time::resume();

        gate.release();
        stopper.await.expect("stop task").expect("stop");

        // 停止が完了したら、両方とも「走っていない」。**0 件ではない。**
        assert_eq!(
            svc.values(),
            Readout::NotRunning,
            "停止後も現在値ハンドルが葉に残っている（取り下げ漏れ）"
        );
        assert_eq!(svc.connections().await, Readout::NotRunning);
    }

    /// 現在値の言い分けを**表で**固定する（純関数 [`values_readout`]）。
    /// 「走っていない」「読めて 0 件」「読めて N 件」が別の値になること、
    /// そして**品質と時刻が落ちない**こと。
    ///
    /// 反証（回帰の検出）: `values_readout` の `None` 分岐を
    /// `Readout::Ready { data: HashMap::new() }` に変えると 2 番目の
    /// `assert_ne!` が落ちる（「走っていない」が「0 件」に潰れる）。
    /// [`CurrentSampleView`] から `quality` を外すと最後の `assert_eq!` が落ちる。
    #[test]
    fn the_values_readout_keeps_not_running_zero_and_real_samples_apart() {
        let not_running = values_readout(None, &[]);
        assert_eq!(not_running.as_str(), "notRunning");
        assert!(
            not_running.data().is_none(),
            "走っていないのに中身がある: {not_running:?}"
        );

        let zero = values_readout(Some(HashMap::new()), &[]);
        assert_eq!(zero.as_str(), "ready", "0 件は「読めた」: {zero:?}");
        assert!(zero.data().expect("ready").is_empty());
        assert_ne!(
            zero.as_str(),
            not_running.as_str(),
            "「読めて 0 件」と「走っていない」が同じ値になっている"
        );

        let samples: HashMap<String, CurrentSample> = [
            (
                "tag:1".to_string(),
                CurrentSample {
                    value: Some(1.5),
                    ptime_ms: 42,
                    quality: Quality::Good,
                },
            ),
            (
                "tag:2".to_string(),
                CurrentSample {
                    value: None,
                    ptime_ms: 43,
                    quality: Quality::Bad,
                },
            ),
            (
                "tag:3".to_string(),
                CurrentSample {
                    value: Some(2.0),
                    ptime_ms: 44,
                    quality: Quality::Stale,
                },
            ),
        ]
        .into_iter()
        .collect();
        let json =
            serde_json::to_value(values_readout(Some(readings(samples)), &[])).expect("serialize");
        assert_eq!(json["state"], "ready");
        assert_eq!(
            json["data"]["tag:1"],
            serde_json::json!({ "value": 1.5, "ptimeMs": 42, "quality": "good" , "lastGoodMs": null })
        );
        assert_eq!(
            json["data"]["tag:2"],
            serde_json::json!({ "value": null, "ptimeMs": 43, "quality": "bad" , "lastGoodMs": null }),
            "読めなかったサンプルの値を 0 に潰していないか"
        );
        assert_eq!(
            json["data"]["tag:3"],
            serde_json::json!({ "value": 2.0, "ptimeMs": 44, "quality": "stale" , "lastGoodMs": null })
        );
    }

    /// **#408 レビュー P2-2 の受入条件**: **非有限の値（NaN・`+∞`・`-∞`）が
    /// 「`value: null` なのに `quality: good`」で公開されない**。
    ///
    /// `serde_json` は非有限の `f64` を `null` にするので、内部の値をそのまま
    /// 写すと**数値として使えないのに品質は good** という自己矛盾した形が
    /// ワイヤに出る（このモジュールの doc「非有限の浮動小数点は公開する形で
    /// 正規化する」）。画面は品質を見て異常を判別できなくなる。
    ///
    /// 3 つの非有限値を**品質 good のまま**渡し、公開型 → JSON まで通して
    /// 確かめる。あわせて**有限値の Good / Bad / Stale と `ptimeMs` の既存の
    /// 扱いが変わっていない**ことも同じ表で押さえる（正規化が正常な値を
    /// 巻き込んでいないこと）。
    ///
    /// 反証（回帰の検出）: [`CurrentSampleView`] の [`From`] から
    /// `is_finite()` の分岐を外して `value`/`quality` をそのまま写す実装に
    /// 戻すと、非有限の 3 件が `{"value":null,...,"quality":"good"}` になり、
    /// `quality` の `assert_eq!` が落ちる。
    #[test]
    fn a_non_finite_sample_is_never_published_as_null_with_good_quality() {
        let non_finite = [
            ("tag:nan", f64::NAN),
            ("tag:inf", f64::INFINITY),
            ("tag:neg-inf", f64::NEG_INFINITY),
        ];
        let samples: HashMap<String, CurrentSample> = non_finite
            .iter()
            .enumerate()
            .map(|(index, (key, value))| {
                (
                    (*key).to_string(),
                    CurrentSample {
                        // **品質は good のまま**渡す（Modbus のデコードが
                        // 非有限値を除外していないので、実際にこう来る）。
                        value: Some(*value),
                        ptime_ms: 100 + index as i64,
                        quality: Quality::Good,
                    },
                )
            })
            .collect();

        let json =
            serde_json::to_value(values_readout(Some(readings(samples)), &[])).expect("serialize");
        assert_eq!(json["state"], "ready");
        for (index, (key, value)) in non_finite.iter().enumerate() {
            let row = &json["data"][*key];
            assert_eq!(
                *row,
                serde_json::json!({
                    "value": serde_json::Value::Null,
                    "ptimeMs": 100 + index as i64,
                    "quality": "bad",
                    "lastGoodMs": serde_json::Value::Null,
                }),
                "非有限値（{value}）が「値は null なのに品質は good」で公開されている: {row}"
            );
        }

        // 有限値の扱いは**変わっていない** - 3 つの品質がそのまま載り、
        // `Bad` の `value: None` も 0 に潰れない。
        let finite: HashMap<String, CurrentSample> = [
            (
                "tag:good".to_string(),
                CurrentSample {
                    value: Some(1.5),
                    ptime_ms: 42,
                    quality: Quality::Good,
                },
            ),
            (
                "tag:bad".to_string(),
                CurrentSample {
                    value: None,
                    ptime_ms: 43,
                    quality: Quality::Bad,
                },
            ),
            (
                "tag:stale".to_string(),
                CurrentSample {
                    value: Some(-0.0),
                    ptime_ms: 44,
                    quality: Quality::Stale,
                },
            ),
        ]
        .into_iter()
        .collect();
        let json =
            serde_json::to_value(values_readout(Some(readings(finite)), &[])).expect("serialize");
        assert_eq!(
            json["data"]["tag:good"],
            serde_json::json!({ "value": 1.5, "ptimeMs": 42, "quality": "good" , "lastGoodMs": null })
        );
        assert_eq!(
            json["data"]["tag:bad"],
            serde_json::json!({ "value": null, "ptimeMs": 43, "quality": "bad" , "lastGoodMs": null }),
            "読めなかったサンプルの品質が正規化で書き換わっている"
        );
        assert_eq!(
            json["data"]["tag:stale"],
            serde_json::json!({ "value": -0.0, "ptimeMs": 44, "quality": "stale" , "lastGoodMs": null }),
            "有限値（`-0.0` も有限）を非有限と取り違えている"
        );
    }

    /// 接続状態の言い分けを**表で**固定する（純関数 [`connections_readout`]）。
    /// 3 つ目の結末（[`Readout::Unavailable`]）は上限を掛けている
    /// [`CollectorService::connections`] 側の担当で、
    /// `reading_current_values_does_not_wait_behind_a_slow_stop_...` が見ている。
    ///
    /// 反証（回帰の検出）: `connections_readout` の `None` 分岐を空の `Ready` に
    /// 変えると `assert_ne!` が落ちる。
    #[test]
    fn the_connections_readout_keeps_not_running_zero_and_real_connections_apart() {
        let not_running = connections_readout(None);
        assert_eq!(not_running.as_str(), "notRunning");
        assert!(not_running.data().is_none());

        let zero = connections_readout(Some(ConnectionSnapshot::default()));
        assert_eq!(zero.as_str(), "ready");
        assert!(zero.data().expect("ready").is_empty());
        assert_ne!(
            zero.as_str(),
            not_running.as_str(),
            "「接続 0 件」と「走っていない」が同じ値になっている"
        );

        let statuses: HashMap<String, ConnectionStatus> = [
            ("conn:1".to_string(), ConnectionStatus::Connected),
            (
                "conn:2".to_string(),
                ConnectionStatus::Reconnecting { attempt: 3 },
            ),
            ("conn:3".to_string(), ConnectionStatus::Stopped),
        ]
        .into_iter()
        .collect();
        // #413: conn:2 だけがシミュレータ相手。地図に無いキー（conn:9 =
        // 計画に入らなかった接続）が紛れていても、行は増えない。
        let simulated: HashSet<String> = ["conn:2".to_string(), "conn:9".to_string()]
            .into_iter()
            .collect();
        let json = serde_json::to_value(connections_readout(Some(ConnectionSnapshot {
            statuses,
            simulated,
        })))
        .expect("serialize");
        assert_eq!(json["state"], "ready");
        assert_eq!(
            json["data"].as_object().expect("map").len(),
            3,
            "行は状態の地図の分だけ"
        );
        assert_eq!(
            json["data"]["conn:1"],
            serde_json::json!({"status": "connected", "simulation": false})
        );
        assert_eq!(
            json["data"]["conn:2"],
            serde_json::json!({"status": "reconnecting", "attempt": 3, "simulation": true}),
            "再接続の試行回数はヘルス表示の実用情報なので落とさない"
        );
        assert_eq!(
            json["data"]["conn:3"],
            serde_json::json!({"status": "stopped", "simulation": false})
        );
    }

    fn plc_row(id: i64, enabled: bool, simulation: bool) -> banto_tags::PlcConnection {
        banto_tags::PlcConnection {
            id,
            name: format!("plc{id}"),
            protocol: "modbus-tcp".to_string(),
            enabled,
            simulation,
            settings: Default::default(),
            settings_version: 1,
        }
    }

    /// #413: シミュレータ相手の接続の選び方（純関数
    /// [`simulated_connection_keys`]）を表で固定する。**有効**かつ
    /// `simulation = true` の接続だけ、`conn:<id>` の綴りで。
    ///
    /// 反証（回帰の検出）: `conn.enabled &&` を消すと conn:3 が入って落ちる。
    /// キーを `format!("{}", conn.id)` にすると状態の地図と突き合わず落ちる。
    #[test]
    fn only_enabled_simulation_connections_are_reported_as_simulated() {
        let snapshot = RegistrySnapshot {
            connections: vec![
                plc_row(1, true, false),
                plc_row(2, true, true),
                plc_row(3, false, true),
            ],
            groups: Vec::new(),
            tags: Vec::new(),
            secrets: Vec::new(),
        };
        let keys = simulated_connection_keys(&snapshot);
        let expected: HashSet<String> = ["conn:2".to_string()].into_iter().collect();
        assert_eq!(keys, expected);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn alarm_history_and_gaps_are_scoped_before_paging_and_hide_internal_details() {
        use banto_historian::events::{
            EventBody, EventCategory, EventStore, FeedCommit, GapRange, GapReason, NewEvent,
            NewGap, LOCAL_PRODUCER,
        };
        use banto_tstore::{DataPlace, LocalDate, ManualClock};
        let dir = TempDir::new();
        let store = EventStore::open(
            &DataPlace::Path(dir.path().to_path_buf()),
            Arc::new(ManualClock::new(172_800_000, 0)),
            "test",
        )
        .await
        .unwrap();
        store.register_producer("plant-A", "設備").await.unwrap();
        let feed = store
            .start_feed("plant-A", "history-A", None)
            .await
            .unwrap();
        let event = |producer: &str, id: &str, category, kind: &str, at| NewEvent {
            producer: producer.to_owned(),
            producer_event_id: id.to_owned(),
            body: EventBody::new(category, kind, at),
        };
        for result in store
            .append(&[
                event(
                    LOCAL_PRODUCER,
                    "one",
                    EventCategory::Threshold,
                    "threshold_entered",
                    100,
                ),
                event(LOCAL_PRODUCER, "two", EventCategory::Alarm, "occurred", 300),
                event(
                    "plant-A",
                    "external",
                    EventCategory::Collection,
                    "plc_connected",
                    400,
                ),
            ])
            .await
            .unwrap()
        {
            result.unwrap();
        }
        let mut alarm = event("plant-A", "alarm", EventCategory::Alarm, "occurred", 200);
        alarm.body.payload =
            Some(serde_json::json!({"alarm_id":"high-temp","detail":"private-value"}));
        alarm.body.actor_name = Some("private-actor".into());
        let day = LocalDate::new(1970, 1, 1);
        let results = store
            .advance_feed(
                feed.feed_id,
                &FeedCommit {
                    events: vec![
                        alarm,
                        event("plant-A", "bad-id", EventCategory::Alarm, "", 210),
                    ],
                    gaps: vec![
                        NewGap {
                            producer: "plant-A".into(),
                            reason: GapReason::RetentionExpired,
                            range: GapRange::Days {
                                first_day: day,
                                last_day: day,
                                seq: Some((1, 4)),
                            },
                            count: Some(4),
                        },
                        NewGap {
                            producer: "plant-A".into(),
                            reason: GapReason::HistoryRecreated,
                            range: GapRange::Days {
                                first_day: day,
                                last_day: LocalDate::new(1970, 1, 2),
                                seq: None,
                            },
                            count: None,
                        },
                    ],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(results[0].is_ok() && results[1].is_err());
        let first = CollectorService::read_event_store(&store, EventPage::new(None, Some(1)))
            .await
            .unwrap();
        assert_eq!(first.total_count, 2);
        assert_eq!(first.rows[0].kind, "alarm:occurred");
        assert_eq!(first.rows[0].connection_name.as_deref(), Some("plant-A"));
        assert_eq!(first.rows[0].tag_name.as_deref(), Some("high-temp"));
        assert!(first.gap_in_period && !first.alarm_gaps_more);
        let wire = serde_json::to_value(&first).unwrap();
        assert!(!wire.to_string().contains("private-"));
        assert!(!wire.to_string().contains("detail"));
        let gaps = wire["alarmGaps"].as_array().unwrap();
        assert_eq!(gaps.len(), 3);
        assert_eq!(gaps[0]["reason"], "rejected");
        assert_eq!(gaps[0]["eventId"], "bad-id");
        assert_eq!(gaps[1]["reason"], "retention_expired");
        assert_eq!(gaps[1]["seq"], serde_json::json!([1, 4]));
        assert_eq!(gaps[1]["count"], 4);
        assert_eq!(gaps[2]["reason"], "history_recreated");
        assert_eq!(gaps[2]["firstDay"], "1970-01-01");
        assert_eq!(gaps[2]["lastDay"], "1970-01-02");
        assert!(gaps[2]["count"].is_null() && gaps[2]["seq"].is_null());
        let next = CollectorService::read_event_store(
            &store,
            EventPage {
                as_of_id: Some(first.as_of_id),
                ..EventPage::new(Some(1), Some(1))
            },
        )
        .await
        .unwrap();
        assert_eq!(next.rows[0].kind, "threshold_entered");
        assert!(next.gap_in_period && next.alarm_gaps.is_empty());
        let later = CollectorService::read_event_store(
            &store,
            EventPage {
                from_ms: Some(172_800_000),
                ..EventPage::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(later.total_count, 0);
        assert!(!later.gap_in_period && later.alarm_gaps.is_empty());
        store.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_events_are_listed_without_internal_details() {
        use banto_historian::events::{
            EventBody, EventCategory, EventStore, NewEvent, LOCAL_PRODUCER,
        };
        let dir = TempDir::new();
        let store = EventStore::open(
            &banto_tstore::DataPlace::Path(dir.path().to_path_buf()),
            Arc::new(banto_tstore::SystemClock),
            "test",
        )
        .await
        .unwrap();
        let kinds = ["archive_failed", "archive_rewritten", "abnormal_end"];
        let events = kinds.map(|kind| {
            let mut body = EventBody::new(EventCategory::Store, kind, 100);
            body.internal_detail = Some("private-file-name".into());
            NewEvent {
                producer: LOCAL_PRODUCER.into(),
                producer_event_id: kind.into(),
                body,
            }
        });
        for row in store.append(&events).await.unwrap() {
            row.unwrap();
        }
        let page = CollectorService::read_event_store(&store, EventPage::default())
            .await
            .unwrap();
        assert_eq!(page.total_count, 3);
        assert!(page
            .rows
            .iter()
            .map(|row| row.kind.as_str())
            .eq(kinds.into_iter().rev()));
        assert!(!serde_json::to_string(&page)
            .unwrap()
            .contains("private-file-name"));
        store.close().await.unwrap();
    }

    /// `collect_events` に 1 行入れる。**`detail` を呼び出し側が決められる**
    /// ので、漏れの検査に使える。`EventSink::emit` は `banto-collect` の
    /// `pub(crate)` なので、ここは同じ列に直接書く。
    async fn seed_event(pool: &SqlitePool, ts_ms: i64, kind: &str, detail: Option<&str>) {
        sqlx::query(
            "INSERT INTO collect_events (ts, kind, connection_key, tag_key, level, value, detail) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(ts_ms)
        .bind(kind)
        .bind("conn:1")
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<f64>)
        .bind(detail)
        .execute(pool)
        .await
        .expect("insert collect_events");
    }

    /// **イベント一覧の 3 状態**を表で固定する:
    ///
    /// 1. 記録が 1 件も無い → **読めて 0 件**（`notRunning` ではない）、
    /// 2. **収集は止まったまま**記録が 3 件 → **読める**（過去の記録を
    ///    「走っていないので」と隠さない - このモジュールの doc
    ///    「イベント一覧だけ「走っていない」を返さない」）、
    /// 3. DB が読めない → **読めなかった**（`Unavailable`。**0 件ではない**）。
    ///
    /// 3 の作り方はプールを閉じること - 実際に起こりうる「読めない」
    /// （終了処理中のアクセス、ファイルが失われた等）と同じ経路で
    /// `sqlx` がエラーを返す。
    ///
    /// 反証（回帰の検出）: [`CollectorService::events`] の
    /// `Ok(Err(err)) => Readout::Unavailable` を
    /// `Readout::Ready { data: CollectEventList { rows: vec![], total_count: 0, as_of_id: 0 } }` に
    /// 変えると 3 の `assert_eq!` が落ちる（読めなかったのに「0 件です」と
    /// 答えている）。収集の状態を見て `NotRunning` を返す実装にすると 2 が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_events_list_tells_unreadable_apart_from_zero_rows_and_stays_readable_while_stopped(
    ) {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        assert_eq!(
            svc.state(),
            CollectorState::Stopped,
            "前提: 収集は動いていない"
        );

        // 1. 1 件も無い。
        let empty = svc.events(EventPage::default()).await;
        assert_eq!(
            empty.as_str(),
            "ready",
            "記録が無いだけなのに「読めなかった」/「走っていない」と答えている: {empty:?}"
        );
        let page = empty.data().expect("ready");
        assert!(page.rows.is_empty());
        assert_eq!(page.total_count, 0);

        // 2. 収集は止まったままでも、記録は読める。
        seed_event(&pool, 100, "collection_started", None).await;
        seed_event(&pool, 200, "plc_connected", None).await;
        seed_event(&pool, 300, "collection_stopped", None).await;
        let listed = svc.events(EventPage::default()).await;
        let page = listed
            .data()
            .unwrap_or_else(|| panic!("停止中に過去のイベントが読めない: {listed:?}"));
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.total_count, 3);
        assert_eq!(
            page.rows[0].kind, "collection_stopped",
            "新しい順になっていない: {:?}",
            page.rows
        );

        // 3. 読めない。
        pool.close().await;
        let unreadable = svc.events(EventPage::default()).await;
        assert_eq!(
            unreadable.as_str(),
            "unavailable",
            "読めなかったのに「0 件」と答えている: {unreadable:?}"
        );
        assert!(unreadable.data().is_none());
    }

    /// ページングは**新しい順**で、総件数は**ページングの前**の件数
    /// （`crate::audit::AuditLogService::list` と同じ形）。**同じ `ts` の行が
    /// あっても**ページ境界で重複・欠落しないこと - 並び順の第 2 キーに
    /// `id` を入れてあるのはそのため。
    ///
    /// 反証（回帰の検出）: `read_events` の `ORDER BY` から `, id DESC` を
    /// 外すと、同じ `ts` の 2 行の並びが不定になり、最後の
    /// 「全 id がちょうど 1 回ずつ」が落ちうる（SQLite は同順の行の順序を
    /// 保証しない）。`total_count` をページ内の件数に変えると `assert_eq!` が
    /// 落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_events_list_pages_newest_first_and_reports_the_total_before_paging() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        // ts が重複する行を混ぜる（500 が 2 行）。
        for ts in [100, 200, 300, 500, 500] {
            seed_event(&pool, ts, "plc_connected", None).await;
        }

        let mut seen: Vec<i64> = Vec::new();
        let mut offset = 0;
        loop {
            let readout = svc.events(EventPage::new(Some(offset), Some(2))).await;
            let page = readout.data().expect("ready");
            assert_eq!(
                page.total_count, 5,
                "総件数はページングの前の件数であること: {page:?}"
            );
            if page.rows.is_empty() {
                break;
            }
            assert!(page.rows.len() <= 2, "limit を超えて返している: {page:?}");
            seen.extend(page.rows.iter().map(|row| row.id));
            offset += 2;
        }

        // 新しい順（ts 降順、同 ts は id 降順）= 5,4,3,2,1。
        assert_eq!(
            seen,
            vec![5, 4, 3, 2, 1],
            "ページを跨いだ並びが「新しい順」で一意になっていない"
        );
    }

    /// **公開型が内部情報を持たないこと**（#407 レビュー P2-2 と同じ作法）:
    /// `collect_events.detail` は自由文で、切断理由（接続先を含みうる）や
    /// 書き込みエラー（ファイルパスを含みうる）がそのまま入る列なので、
    /// **ワイヤに出さない**。目印を仕込んで、出てこないことを固定する。
    ///
    /// 落とすのは `detail` **だけ**で、種類・時刻・鍵は残る（画面が表を
    /// 描けなくなっては本末転倒）ことも同時に見る。
    ///
    /// 反証（回帰の検出）: [`CollectEventRow`] に `detail` を足して
    /// `read_events` の `SELECT` にも足すと、目印の `assert!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_event_row_never_carries_the_free_text_detail() {
        const MARKER: &str = "CHRONOGAZER-LEAK-CANARY";
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_event(
            &pool,
            100,
            "plc_disconnected",
            Some(&format!("接続エラー: {MARKER} への接続に失敗しました")),
        )
        .await;

        let json = serde_json::to_value(svc.events(EventPage::default()).await).expect("serialize");
        assert_eq!(json["state"], "ready");
        assert!(
            !json.to_string().contains(MARKER),
            "自由文の detail がワイヤに漏れている: {json}"
        );
        let row = &json["data"]["rows"][0];
        assert!(
            row.get("detail").is_none(),
            "`detail` フィールドがワイヤに出ている: {row}"
        );
        // 落とすのは detail だけ。
        assert_eq!(row["kind"], "plc_disconnected");
        assert_eq!(row["connectionKey"], "conn:1");
        assert_eq!(row["tsMs"], 100);
        assert_eq!(
            json["data"]["totalCount"], 1,
            "総件数の綴りは監査一覧と同じ"
        );
        assert_eq!(
            json["data"]["asOfId"], 1,
            "使ったスナップショット境界が応答に無い: {json}"
        );
    }

    /// **スナップショット境界**（#409 レビュー P2-2）: 画面は 1 つの世代の
    /// 最初の応答で `asOfId` を固定し、後続ブロックに渡す。その間に足された
    /// イベントは**件数にも行にも入らない**ので、ブロック境界で重複も欠落も
    /// 起きない。表が空のときの境界は `0`（どの行も含まない）。
    ///
    /// 反証（回帰の検出）: `read_events` が `page.as_of_id` を無視して常に
    /// その時点の最大 `id` を使うと、2 ブロック目が `id 2` を返し
    /// （1 ブロック目の末尾と重複）、`id 1` が漏れて「全 id がちょうど 1 回
    /// ずつ」と件数の `assert_eq!` が落ちる。`COUNT(*)` から `WHERE id <= ?` を
    /// 外すと件数の `assert_eq!` が落ちる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_events_list_pins_a_snapshot_so_events_added_between_blocks_neither_shift_nor_count(
    ) {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;

        // 表が空: 境界は 0。後から足しても、境界 0 の集合は空のまま。
        let empty = svc.events(EventPage::default()).await;
        let page = empty.data().expect("ready");
        assert_eq!(page.as_of_id, 0, "空の表の境界は 0: {page:?}");
        assert_eq!(page.total_count, 0);

        for ts in [100, 200, 300] {
            seed_event(&pool, ts, "plc_connected", None).await;
        }
        let pinned_empty = svc.events(EventPage::default().as_of(Some(0))).await;
        let page = pinned_empty.data().expect("ready");
        assert!(page.rows.is_empty(), "境界 0 なのに行が入った: {page:?}");
        assert_eq!(page.total_count, 0);
        assert_eq!(page.as_of_id, 0, "渡した境界をそのまま返すこと");

        // 1 ブロック目（境界未指定 = その時点の最大 id = 3）。
        let first = svc.events(EventPage::new(Some(0), Some(2))).await;
        let first = first.data().expect("ready").clone();
        assert_eq!(first.as_of_id, 3);
        assert_eq!(first.total_count, 3);

        // ブロックの合間に新しいイベントが先頭へ足される（id 4、ts 最新）。
        seed_event(&pool, 400, "plc_disconnected", None).await;

        // 2 ブロック目は 1 ブロック目の境界で取る。
        let second = svc
            .events(EventPage::new(Some(2), Some(2)).as_of(Some(first.as_of_id)))
            .await;
        let second = second.data().expect("ready").clone();
        assert_eq!(second.as_of_id, first.as_of_id);
        assert_eq!(
            second.total_count, 3,
            "境界の後に足されたイベントが件数に入った: {second:?}"
        );
        let ids: Vec<i64> = first
            .rows
            .iter()
            .chain(second.rows.iter())
            .map(|row| row.id)
            .collect();
        assert_eq!(
            ids,
            vec![3, 2, 1],
            "ブロック境界で重複・欠落した（境界の後の行が混ざった）"
        );

        // 新しい世代（境界を外す）では新しいイベントが入る。
        let fresh = svc.events(EventPage::new(Some(0), Some(2))).await;
        let fresh = fresh.data().expect("ready").clone();
        assert_eq!(fresh.as_of_id, 4);
        assert_eq!(fresh.total_count, 4);
        assert_eq!(fresh.rows[0].id, 4);
    }

    /// [`EventPage::new`] の丸め（純関数）。`?limit=` は URL に誰でも書けるので
    /// **上限を掛ける**（この口は `viewer` にも開いている）。`0` を素通しに
    /// しないのは、「0 件読めました」という**意味の無い `Ready`** を作らない
    /// ため。
    #[test]
    fn an_event_page_clamps_its_limit_and_defaults_to_the_audit_logs_page_size() {
        assert_eq!(
            EventPage::new(None, None),
            EventPage {
                offset: 0,
                limit: COLLECT_EVENTS_DEFAULT_LIMIT,
                as_of_id: None,
                from_ms: None,
                to_ms: None,
            }
        );
        assert_eq!(
            EventPage::new(None, None).as_of(Some(7)).as_of_id,
            Some(7),
            "スナップショット境界が落ちている"
        );
        assert_eq!(EventPage::new(Some(20), Some(10)).offset, 20);
        assert_eq!(EventPage::new(None, Some(10)).limit, 10);
        assert_eq!(
            EventPage::new(None, Some(0)).limit,
            1,
            "0 件だけ読む要求を素通しにしている"
        );
        assert_eq!(
            EventPage::new(None, Some(u64::MAX)).limit,
            COLLECT_EVENTS_MAX_LIMIT,
            "表全体を 1 リクエストで抜ける"
        );
        assert_eq!(
            EventPage::new(Some(u64::MAX), None).offset,
            i64::MAX as u64,
            "巨大な offset が負に化けて「先頭ページ」に戻ってしまう"
        );
    }

    // --- data.dir の解決 --------------------------------------------------

    #[test]
    fn relative_data_dir_resolves_against_the_app_data_dir() {
        let base = Path::new("C:/appdata");
        assert_eq!(
            resolve_data_dir(base, "./data"),
            base.join("./data"),
            "既定の相対パスは作業ディレクトリではなくデータディレクトリ基準"
        );
    }

    #[test]
    fn absolute_data_dir_is_used_as_is() {
        let base = Path::new("C:/appdata");
        let absolute = if cfg!(windows) { "D:/ts" } else { "/var/ts" };
        assert_eq!(resolve_data_dir(base, absolute), PathBuf::from(absolute));
    }

    #[test]
    fn blank_data_dir_falls_back_to_the_default_location() {
        let base = Path::new("C:/appdata");
        assert_eq!(
            resolve_data_dir(base, "   "),
            base.join("data").join("history")
        );
    }

    // --- 終了の受付（#392 A2 レビュー）------------------------------------

    fn assert_quit_refusal(result: Result<CollectOutcome, BantoError>) {
        match result {
            Err(BantoError::Other(message)) => assert_eq!(message, QUIT_IN_PROGRESS_MESSAGE),
            other => panic!("終了の受付中の開始が明示的に断られていない: {other:?}"),
        }
    }

    /// 印が先: 立っている間の `start`/`restart` は**明示的なエラー**で断られ
    /// （何も投入しない）、`stop` は断らない。印を下ろせば再び受け付ける。
    #[tokio::test]
    async fn starts_are_refused_while_quitting_and_accepted_after_cancel() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;

        assert!(!svc.begin_quit_confirm(), "停止中で受付も無い = 暇");
        assert_quit_refusal(svc.start().await);
        assert_quit_refusal(svc.restart().await);
        assert_eq!(svc.state(), CollectorState::Stopped);
        assert_eq!(svc.pending_starts(), 0, "断った開始を数えに残さない");
        svc.stop().await.expect("停止は断らない");

        svc.cancel_quit_confirm();
        let outcome = svc.start().await.expect("印を下ろせば開始できる");
        assert!(outcome.status.is_running(), "{:?}", outcome.status);
        assert_eq!(svc.pending_starts(), 0, "処理し終えた開始の札は落ちる");
        svc.stop().await.expect("stop");
    }

    /// 開始が先（開始処理の最中）: `begin_quit_confirm` は「忙しい」を返し
    /// （= トレイは「収集中」の文言で確かめ直す）、その後の開始は断られる。
    /// 受け付け済みの開始は最後まで進む。
    #[tokio::test]
    async fn begin_quit_during_a_start_reports_busy() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        seed_one_tag(&pool, "40001").await;
        let gate = Arc::new(StartGate::default());
        let svc = CollectorService::new_for_test_gated(
            pool.clone(),
            dir.path().join("data"),
            fast_options(),
            offline_factory(),
            gate.clone(),
        );
        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        gate.entered.notified().await;
        assert_eq!(svc.state(), CollectorState::Starting);

        assert!(svc.begin_quit_confirm(), "開始中は忙しい側に数える");
        assert_quit_refusal(svc.start().await);

        gate.release.notify_one();
        let outcome = starter
            .await
            .expect("join")
            .expect("印より先に受け付けた開始は断らない");
        assert!(outcome.status.is_running(), "{:?}", outcome.status);
        assert_eq!(svc.pending_starts(), 0);
        svc.stop().await.expect("stop");
    }

    /// 開始が先（キューの中で待っている、状態はまだ `Stopped`）: 状態だけを
    /// 見ると「暇」に見えるが、受付数で「忙しい」と答える。札はコマンドと
    /// 一緒に落ちる（タスクが居なくなってキューごと捨てられた場合も）。
    #[tokio::test]
    async fn a_start_waiting_in_the_queue_counts_as_busy() {
        let dir = TempDir::new();
        let pool = init_db_memory().await.expect("init_db_memory");
        let (svc, mut commands, _reads) =
            CollectorService::new_for_test_with_parked_lifecycle(pool, dir.path().join("data"));
        let starter = {
            let svc = svc.clone();
            tokio::spawn(async move { svc.start().await })
        };
        // 投入されたコマンドを取り出して手元に持つ（= タスクがまだ処理して
        // いない状態のまま、キューの中身を観測できる）。
        let queued = commands.recv().await.expect("start が投入される");
        assert!(matches!(queued, Command::Start(..)));
        assert_eq!(svc.state(), CollectorState::Stopped);
        assert_eq!(svc.pending_starts(), 1);

        assert!(
            svc.begin_quit_confirm(),
            "キューで待っている開始を見落として「暇」と答えている"
        );

        // タスクが処理せずに捨てた（= 居なくなった）: 札が落ち、開始は
        // `Err` で返る（黙って成功にしない、は従来どおり）。
        drop(queued);
        drop(commands);
        let result = starter.await.expect("join");
        assert!(result.is_err(), "{result:?}");
        assert_eq!(svc.pending_starts(), 0, "捨てられたコマンドの札も落ちる");
        assert!(!svc.begin_quit_confirm(), "数え残しが無ければ暇");
    }

    /// 開始と印を同時に走らせ、どの順に並んでも「印を立てた時点で暇
    /// （= トレイは確認せずに終了へ進む）なのに、開始が受け付けられて収集が
    /// 立ち上がった」組み合わせにならないこと。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_start_and_begin_quit_never_silently_stop_a_new_run() {
        for _ in 0..20 {
            let dir = TempDir::new();
            let (pool, svc) = service(&dir).await;
            seed_one_tag(&pool, "40001").await;
            let barrier = Arc::new(tokio::sync::Barrier::new(2));
            let start = {
                let svc = svc.clone();
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    barrier.wait().await;
                    svc.start().await
                })
            };
            let quit = {
                let svc = svc.clone();
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    barrier.wait().await;
                    svc.begin_quit_confirm()
                })
            };
            let started = start.await.expect("join start");
            let busy = quit.await.expect("join quit");
            match started {
                Ok(outcome) => {
                    assert!(outcome.status.is_running(), "{:?}", outcome.status);
                    assert!(
                        busy,
                        "開始が受け付けられたなら、begin_quit_confirm は忙しいと読んでいるはず"
                    );
                }
                Err(err) => {
                    assert_quit_refusal(Err(err));
                    assert!(!busy);
                    assert_eq!(svc.state(), CollectorState::Stopped);
                }
            }
            svc.stop().await.expect("stop");
        }
    }

    /// #392 A2 再レビュー P2-1: 開始の受付（札を取った）直後・キューへの投入の
    /// 前で止めておき、その間に終了処理（取り消せない印 → 終了の `stop`）を
    /// 完了させる。投入を再開しても、開始は**終了の `stop` の後に走らない**
    /// （タスクが処理の直前に断る）。`start` と `restart` の両方。
    #[tokio::test]
    async fn a_start_admitted_before_shutdown_but_enqueued_after_the_final_stop_is_refused() {
        for use_restart in [false, true] {
            let dir = TempDir::new();
            let (pool, svc) = service(&dir).await;
            seed_one_tag(&pool, "40001").await;
            let gate = Arc::new(StartGate::default());
            svc.set_enqueue_gate(gate.clone());

            let starter = {
                let svc = svc.clone();
                tokio::spawn(async move {
                    if use_restart {
                        svc.restart().await
                    } else {
                        svc.start().await
                    }
                })
            };
            gate.entered.notified().await;
            assert_eq!(svc.pending_starts(), 1, "札は取ってある（未投入）");

            // 終了処理: 取り消せない印を立て、終了の stop を投入して完了させる。
            assert!(svc.begin_shutdown(), "受付済みの開始は忙しい側に数える");
            svc.stop().await.expect("終了の stop");
            assert_eq!(svc.state(), CollectorState::Stopped);

            // 止めていた開始を投入させる。
            gate.release.notify_one();
            assert_quit_refusal(starter.await.expect("join"));
            assert_eq!(
                svc.state(),
                CollectorState::Stopped,
                "終了の stop の後に収集が立ち上がっている (restart={use_restart})"
            );
            assert_eq!(svc.pending_starts(), 0);
        }
    }

    /// #392 A2 再レビュー P2-2: OS の終了経路が取り消せない印を立てた後に、
    /// 遅れて届いたトレイの答えが「確かめ直す」（一時的な印を立てて下ろす）を
    /// 行っても、開始は断られ続ける。`QuitGate::answer` が AskAgain で行う
    /// 呼び出し（`begin_quit_confirm` が忙しいを返す → `cancel_quit_confirm`）を
    /// そのまま再現する。
    #[tokio::test]
    async fn a_late_ask_again_cannot_lift_the_shutdown_mark() {
        let dir = TempDir::new();
        let (pool, svc) = service(&dir).await;
        seed_one_tag(&pool, "40001").await;
        let outcome = svc.start().await.expect("収集を開始できる");
        assert!(outcome.status.is_running());

        // OS のシャットダウンで後始末に入った（取り消せない印）。
        assert!(svc.begin_shutdown());
        // 遅れて届いた同意: まだ走っているので忙しい → AskAgain → 一時的な印を下ろす。
        assert!(svc.begin_quit_confirm());
        svc.cancel_quit_confirm();

        assert_quit_refusal(svc.start().await);
        assert_quit_refusal(svc.restart().await);
        svc.stop().await.expect("stop");
        assert_quit_refusal(svc.start().await);
        assert_eq!(svc.state(), CollectorState::Stopped);
    }
}
