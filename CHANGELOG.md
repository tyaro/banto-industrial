# 変更履歴 (Changelog)

banto-industrial のリリースノート。日付は JST。バージョンは [SemVer](https://semver.org/lang/ja/) 準拠（`publish = false` のワークスペースで、タグはリポジトリ状態の目印）。

## 未リリース

- **Hub** の管理者は、接続・収集グループ・公開経路・タグ・ワード列の設定案を [設定一括適用 API](docs/hub/config-bundle-design.md) で保存済み設定と比較し、収集停止中にまとめて保存できます。確認後に設定が変わると再確認を求めます。変更と監査記録は一緒に保存されます。

- **Hub** で、管理者が登録した SLMP の連続ワードを一度に最大 8,192 語まで範囲指定で読み書きできるようにしました。周期収集・生存信号と同じ接続では期限と余裕の設定が必要です。書き込みの途中で通信が切れた場合は監査で確認済み・結果不明・未送信の語数を確認できます（[登録と利用手順](docs/hub/word-block-design.md)、#1583）。

- **Hub** で PostgreSQL の表・ビューをページ単位で照会できるようにしました。管理者が公開列、絞り込み、並べ方、行キーを指定し、下流アプリで一覧表示や CSV 作成に使えます（[設定とページ取得](docs/hub/banto-hub-operations.md#一覧照会の設定とページ取得)、#577）。

- **Hub** で PostgreSQL の既設表に 1 バッチ 1 行を登録できるようにしました。記録名とバッチ識別子の重複を検出し、結果不明時は受付を停止して管理画面から照合できます。DB 登録受付は起動時に停止します（[設定と復旧手順](docs/hub/banto-hub-operations.md#バッチ登録の設定と復旧)、#1580）。

- **Hub** で PostgreSQL の表・ビューからレシピ番号に一致する 0 件または 1 件を取得できるようにしました。照会方式を明示した定義だけを DB 操作専用キーに公開し、複数件のときは行を返しません（[設定と利用手順](docs/hub/banto-hub-operations.md#レシピ照会の-db-操作専用キー)、#1581）。

- **Hub（0.3.0-alpha.10 開発版）** に PostgreSQL の照会・登録定義を管理する画面と DB 操作専用キーを追加しました。接続先の列・権限・一意制約を検証し、有効版ごとに操作を許可します。登録用の接続は下書き保存から接続削除まで専用になります（[設計と手順](docs/hub/db-resources-design.md)、#577・#1581・#1580）。

- ChronoGazer の旧「日報」（`/daily-report`）と `GET /api/collect/daily-report`、Tauri `collect_daily_report` を廃止しました。日報は「帳票」で定義を選んでください。API は `GET /api/reports/{id}/daily?date=YYYY-MM-DD`、Tauri は `reports_daily` を使用します。末尾の集計方法が変わります。[移行手順](apps/chronogazer/README.md#旧日報からの移行)をご確認ください。

- Banto の Rust クレートと `@banto/*` パッケージを v14.0.0 に更新しました。

## v0.3.0-alpha.9 — 2026-12-18（アルファ）

Hub の運転状態と操作を共通ヘッダーにまとめ、書込み監査の保持と停止時の処理、PLC の時計合わせを改善しました。Windows 実機での運転バーと alpha.8 からの上書き更新は配布前の確認項目です。

**更新の前に確かめること**

- これまで書込み監査に保持の削除がなかったため、更新後の最初の剪定で既定の 90 日・200 万行を超える古い行が削除されます。必要な監査を残せるよう、更新前に DB をバックアップしてください。
- 旧版のアプリと新版の TLS 1.3 接続では、鍵交換のための往復が 1 回増えます。

### 変更

- Hub のヘッダーに、どの画面でも運転の状態と「運転／停止」のボタンを出すようにしました（#1210）。デスクトップのアプリでは「サービス運転／サービス停止」も出ます。全 PLC シミュレーションの開始は、今までどおり状態画面にあります。
- PLC の時計合わせで、成功と答えたのに時計が変わっていない場合を見逃さないようにしました（#1162）。特殊リレーの方式（`special_relay`）は、PLC の SM213（時計データの読み出しの依頼）が ON だと、書いた時刻が PLC の今の時計で上書きされて合わせられないため、何も書かずに断るようになります（SM213 を OFF にするか、`handshake` の方式を使ってください。Hub から PLC の時計を読むには SM213 が ON である必要があります）。また、どの方式でも、成功の後に読んだ PLC の時計が PC と 5 秒を超えてずれていれば、成功ではなく「確かめられなかった・合っていない」（`verificationFailed`）として記録し、監査も失敗にします。合わせた後の時計が読めなかったときは成功のままですが、確かめていないことを文に残します。
- Hub の書込み監査（`hub_write_audit`）に保持の削除を加えました（#1546）。既定は 90 日・2,000,000 行で、先に当たったほうで古い行から消えます。起動直後と 1 時間ごとに実行し、設定は管理者用の `GET/PUT /api/write-audit/config` で変えます（`null` で無制限）。これまで削除が無かったため、**更新の後の最初の剪定で、範囲外の古い行が消えて戻せません**。1 日約 4.6 万行なら 200 万行は約 43 日分なので、それより古い行を残すかを更新の前に決め、残すなら DB を控えてください。ファイルのサイズは縮みません。
- TLS の rustls を 0.23.49 に更新しました。暗号の実装（ring）は変えません。鍵交換は P-384 を優先するようになります。以前の版のアプリとも接続できますが、以前の版のアプリから新しい版へ TLS 1.3 でつなぐときは、接続の始めの往復が 1 回増えます。

- Hub 停止時に、記録の剪定と監査の流し込みの定期処理に終了の合図を送り、DB の後始末とバックグラウンド処理の完了を待つようにしました（#1556）。制限時間内に処理が終わらなかった場合はプロファイルの排他を保持します。
- Rust の Windows API バインディング `windows-sys` を 0.101 に更新しました（#1553）。
- ChronoGazer の日ごとの締め・補正・退避・掃除の実装を共通クレート `banto-historian` に移し、今後の出来事の記録・読取りに使うライブラリを追加しました（#1554、#1559、#1565、#1566）。出来事の記録・読取りを製品につなぐ作業は今後の段階です。

## v0.3.0-alpha.8 — 2026-12-16（アルファ）

Hub の API キーと公開の仕組みを変え、警報サーバー（`banto-alarm-server`）を初めて配布に含めます。Hub・ChronoGazer の DB マイグレーションが加わるので、更新の前に DB を控えてください（前の版へ戻すときに要ります）。この版全体の実機確認は済んでいません。受入で確かめた範囲は [権限簡素化の設計書 §12](docs/hub/hub-access-simplification-design.md) にあります。

**更新の前に確かめること**

- `banto-hub-bootstrap` で Hub のキーを発行するアプリ（temp-scada など）は、Hub と更新時期を揃えてください。すでに発行済みのキーはそのまま使えます。
- 自動の書込みがある設備では、書込みを続けている間の値の更新と操作の応答を、実際の PLC で確かめてから更新してください。

### 変更

- 警報サーバー `banto-alarm-server` を追加しました（#1439）。Hub の警報のビットを判定して履歴に残し、SCADA に今の警報・変化の配信・確認・履歴・定義の適用の口を出す Windows サービス（`BantoAlarmServer`）です。待ち受けは既定で `127.0.0.1:8725`、LAN へは TLS だけで出せます。Hub のインストーラには入っておらず、単体の exe と設定の雛形（`banto-alarm-server.toml.example`）を配布します。

- Hub の収集グループごとに、外へ公開する経路（OPC UA・REST/WebSocket・gRPC・MCP・MQTT）を切り替えられるようにしました。既定は全経路に公開で、更新だけでは変わりません。非公開にすると、その経路から見えず書けなくなり、OPC UA はノードが消えます。MQTT は発行が止まりますが、**ブローカーに残った保持値は、削除をブローカーが受け取るまで残ります**。グループの設定タブの「削除待ち」が無くなったことを確かめてください。以前の発行先など、今の設定で処理できない分はその件数が画面に出るので、ブローカー側で確かめて消してください。

- Hub のタグに書込みの種類「生存信号」を足しました（#1502）。1 秒ごとに書くような監視用のタグに付けると、成功のたびに監査の行を残さず、最後の成功・回数・失敗を書込み監査のページと API で見せます。途絶えの判定と通知はしません。

- ネイティブの SLMP ドライバで、iQ-R のグローバルラベル（`@名前`）を読み書きできるようにしました（#1501）。LREAL（`f64`）はラベルだけが対象です。Q の接続では使えません。

- ネイティブの SLMP ドライバで、PLC の時計を合わせられるようにしました（#1501・#1505）。PLC の回路とやりとりする方式と、特殊リレーの方式を接続ごとに選べます。接続先を変えたときは保留になり、番地を確かめて再開します。実機での受入は済んでいません。

- ChronoGazer が、締めた日の記録を長期保存用の Parquet（`data.dir` の下の `archive\`）へ書き出し、トレンド・期間 CSV・日報がそこからも読むようにしました（#1306）。記録の無い期間、読めない系列、保存したときと単位が違う期間には印や注記が付きます。値は今のタグの単位で出します。

- ChronoGazer に帳票の定義と、日報・月報・年報の途中経過の画面を足しました（#1232）。締めた後の完成版と xlsx の出力はまだありません。

- 画面に使う Svelte・SvelteKit・Vite と、TLS の rustls（0.23.47、早期データの検査漏れの修正を含む）、証明書を作る rcgen、システム情報を読む sysinfo を更新しました。製品の使い方は変わりません。

- Hub は書込みの頻度を制限しなくなりました。以前はタグごとに 60 秒に 10 回・全体で 30 回を超えると API キーが止まり、読取りまで止まっていましたが、書込みの意味を知っている書き手（SCADA の action の実績取得のハンドシェイクなど）に頻度の責任を移しました。通常の書込みは何回続けても断られず、キーも止まりません（自動の書込みは書き手の側で暴走よけを持ってください）。書込みは収集と同じ接続を使うので、書込みが多いと値の更新や操作の応答が遅れることがあります。自動の書込みがある設備では、更新の前に実機で確かめてください。生存信号のタグへの API キーの単発の書込みの上限（タグごとに 1 秒に 2 回）だけは残り、超えた回は 429 で断られますが、キーは止まりません（書込み監査に「拒否」・理由 `rate_limited` として 60 秒に 1 行）。以前の上限で止まったキーは、管理者による解除が引き続き必要です。SCADA 以外の書き手が暴走しても Hub は自動では止めません。

- Banto の Rust クレートと `@banto/*` パッケージを v13.1.0 に更新しました。

- Hub の新しい API キーは、各経路に公開された値を読み、書込みの条件を満たす公開済みの `writable` タグに書き込めます。管理画面は発行前にこの権限を示します。更新前のキーは旧方式で動き続けます。一覧から増える権限を確認して、同じキーを新方式に切り替えるか、別のキーを発行できます。読み書きの範囲はグループの公開設定とタグの `writable` で管理します。旧版の `banto-hub-bootstrap` による新規発行は 422 になるため、Hub と bootstrap を使うアプリは更新時期を揃えてください。

- Hub の API キーによる単発・一括書き込みで、保存した書き込み先が稼働中の設定と食い違う場合に、古い接続や番地への送信を防ぐようにしました（#1525）。

- 警報サーバーが `alarm.ack` スコープを持つ SCADA の API キーで警報の確認を受け付けます。履歴とライブ配信では、SCADA が申告した利用者と、警報サーバーが認証した利用者を区別できます。既存の `alarm.read` キーには確認権限が付きません。SCADA 側の切替は別途必要です。

- 警報サーバーと ChronoGazer が別 PC の Hub に参加できるようになりました。`identity-probe` で発行元 ID、LAN 用証明書と署名用公開鍵の指紋を確認し、`join-identity` で照合します。

- Hub の Windows 既定サービスとコンソール版で、LAN 用の HTTPS / WSS を有効にできるようにしました。ロックダウンと平文 HTTP のループバック限定が必要です。既定では無効で、同じ PC 用の証明書やポートは変わりません。

- Hub の書込み監査に、ログインしたアカウントの識別子を記録するようにしました。同じ利用者名を別の人が使っても、識別子で操作を区別できます。更新前の書込み、ログインなしの操作、API キーによる書込みには識別子が付きません。

- ChronoGazer のデスクトップ版とサービス版で、同じ PC の Hub による共通認証を選べるようにしました。既存の自前認証はそのまま使えます。参加には別の新規データフォルダが必要です。参加中の HTTP 接続はこの PC 内に限ります。

- 警報サーバーの利用者を同じ PC の Hub で管理するようにしました。新しいデータフォルダで `join-identity` を実行してください。旧 DB と旧バックアップは使えないため保管してください。定義と API キーは再設定が必要です。ACK と定義の適用には Hub の利用者識別子を記録します。

- Hub の Windows サービスを、同じ PC のアプリ向けの共通認証の発行元として準備できるようにしました。参加アプリの登録にはロックダウンが必要です。登録が残る間はロックダウンを解除できません。DB に 0116・0117 を追加します。Hub は鍵の準備前も、新しい利用者名は 128 文字、表示名の作成・変更は 256 文字を上限とし、制御文字を拒否します。既存の利用者名・表示名は変更しません。

- banto を v12.0.0 から v13.0.0 に更新しました。共通の利用者管理に参加するアプリ向けの管理者確認と、Tauri 向けの接続状態の取得に対応した版です。各製品のログイン方法と既存の DB はこの更新では変わりません。

- banto を v11.4.0 から v12.0.0 に更新しました。Hub・ChronoGazer・警報サーバーは起動時に監査ログに利用者の識別子を保存する列（`actor_uid`）を追加します。過去の記録は空欄のままで、ログイン方法は変わりません。

- Tauri のバンドル識別子を `dev.tyaro.*` から `com.bantoworks.*` に変えました（ChronoGazer のシェル `com.bantoworks.chronogazer`・そのインストーラ `com.bantoworks.chronogazer-setup`、Hub のシェル `com.bantoworks.banto-hub-shell`・インストーラ `com.bantoworks.banto-hub`、OS キーリングのサービス名 `com.bantoworks.chronogazer`）。現場には未導入（アルファの試験版は導入済みの試験機あり）のため、旧い識別子のフォルダ（WebView のデータ・既読の印）と保存済みの資格情報は引き継ぎません。アルファを入れた試験機では、上書き更新の後に ChronoGazer の自動ログインの資格情報を登録し直してください（インストール先・アンインストールの登録は製品名で決まるので上書き更新になり、`%ProgramData%` のデータはそのまま）。以前の版の旧データの場所（`%APPDATA%\dev.tyaro.chronogazer\`）の判定は変えていません。
- ChronoGazer の時系列データ（tstore の SQLite）の保持の削除を再開しました（#1306 ⑤b）。保持日数を過ぎた日のうち、2 段目（`data.dir` の下の `archive\` の Parquet）に書き出して 24 時間以上たち、書き出しを確かめ直せたものだけを、**消さずに `data.dir` の下の `archive-evacuated\` へ移し、移してから 30 日たったら退避からも消します**。退避するのは `-wal` の中身を書き戻した本体のファイル 1 つで、名前に退避した時刻を付けます（`<元の名前>.evacuated-<数字>`）。書き出しを確かめられない日と、#1416 より前の版で書いた古いファイルは残します。2 段目が壊れた日は、30 日のうちなら退避から SQLite を戻して書き出し直せます（手順は ChronoGazer の README の「退避からの復旧」）。**ディスクの使用量**: 保持日数分の SQLite に加えて退避の 30 日分の SQLite を使い、2 段目の Parquet は消さずに溜まります。初回の巡回で、保持期限を過ぎていて確かめられた元は、まとめて退避される場合があります。
- banto を v11.4.0 に上げました（v11.1.0 から。Rust クレートと npm `@banto/*` とも。migration の追加なし）。画面では、長い値の入った狭い入力欄からキーボードでピッカーを開くとすぐ閉じていたのが直りました（banto#1153）。バックアップは添付の置き場を渡していないので添付込みにはならず、従来どおり DB だけです（起動時の復元の共通の経路は上流で変わったため、配布前に旧版の DB の復元を確かめます）。

## v0.3.0-alpha.7 — 2026-12-05（アルファ）

alpha.6 の次の配布物で、変更は ChronoGazer の Hub 経由のつなぎの削除（#1324 段 5）だけです。DB マイグレーションは banto-tags の `0028`（Hub と ChronoGazer の両方）と ChronoGazer の `0110` が加わります。配布物と検査和の一覧（`SHA256SUMS-hub.txt`・`SHA256SUMS-chronogazer.txt`）の形は alpha.6 と同じです。この版全体の実機確認は済んでいません。

ChronoGazer の Hub 経由の専用のつなぎを消しました（#1324 段 5）。**v0.3.0-alpha.6 で配布済みの機能の削除で、互換はありません**（オーナー決定 2026-12-05）。Hub の値は、Hub の OPC UA サーバー（`opc.tcp://127.0.0.1:4840/`。既定で無効なので Hub の設定で有効にする）から OPC UA のドライバで読みます。手順は ChronoGazer の README の「OPC UA でつなぐ」と「alpha.6 から上げるとき」。

アルファ版のため、移行の手当（付け替え・手順書）はしません。旧い設定が要るなら、**新しい版のセットアップの前に** ChronoGazer を止めて DB と履歴の保存先を退避してください（インストーラは上書きの前に動いていたサービスを再開するので、セットアップの途中で移行が始まります）。alpha.6 の ChronoGazer のために Hub で発行された API キーは Hub に残ります。失効するのは **ChronoGazer 専用で、ほかで使っていないと確かめられたキーだけ**にしてください。共有のキー・手で採用したキーもあり、名前だけでは判別できないので、**判別できなければ失効しないでください**。

- ChronoGazer の画面から Hub 経由のつなぎを消しました（#1407）。「設定 > Hub接続」、記録のタグの「Hub から追加」、ペンの選択の Hub のカタログがなくなり、ペンは登録済みのタグ（`tagId`）だけで指します。
- ChronoGazer の Rust から Hub 経由のつなぎを消しました（#1408）。REST の `/api/hub*` と `POST /api/tags/from-hub`、Tauri の Hub のコマンド、MCP と表示グループの `hubTag`・`hubTagGroup`、Hub の API キーの保存（`secrets\hub-keys\`。サービスと elev も作りません）がなくなります。ChronoGazer は `banto-hub-bootstrap`・`banto-tagclient`・`banto-hub-tls-trust`・`banto-secret-store` に依存しなくなりました（crate は Hub・Sink・temp-scada などが使うので残します）。
- 接続の種別 `hub` を消しました（#1410）。banto-tags の migration `0028` が `idx_plc_connections_single_hub` と外部名のトリガを落とし、残っている `hub` の接続を配下のタグ・収集グループ・秘密ごと消します（Hub と ChronoGazer の DB の両方で走ります。Hub は `hub` を不明な種別として断ります）。ChronoGazer は 0028 の前に、そのタグを指す表示グループのペン・自由トレンドのペン・記録項目の設定を消し、migration `0110` が設定の `hub.record`・`hub.installation_id` を消します。**記録済みの履歴ファイルは消しません**（その系列は画面から辿れなくなります。タグ ID は再利用されません）。`banto-collect` の `HubSource` などは消え、Hub の取り込み口 `push` が使う `ExternalSource` は残ります。

## v0.3.0-alpha.6 — 2026-12-05（アルファ）

alpha.4 の次の配布物です。タグ `v0.3.0-alpha.5`（`66fa1303`）は配布物（インストーラ）を作らない参照用のタグで、版の表記は alpha.4 のままでした。この版は alpha.5 の節と、下の alpha.6 の節の変更をすべて含みます。**この版から ChronoGazer のインストーラ（`ChronoGazer_0.3.0-alpha.6_x64-setup.exe`）も配布物に入ります。** DB マイグレーションは Hub の 0113（書込み監査の作り直し）が加わります。この版全体の実機確認は済んでいません（Windows の配布版での受け入れ、別ウィンドウの見張り、OPC UA の記録は未確認）。**alpha.4 から上げるときの注意:** 上げる前に Hub と ChronoGazer を止め、**Hub の DB と記録（`profiles/<id>/data`）、ChronoGazer の DB と履歴の保存先を、それぞれ組にして退避してください**。alpha.5 の節のとおり banto v8 で DB が作り直しになり、alpha.4 の DB は起動時に断られます（移行はありません）。Hub の記録を置いたまま新しい DB で収集を始めると、同じ鍵の履歴へ追記が続くので、新しい版は空の置き場と新しい履歴の保存先で始めてください。設定は入れ直し、Hub は止めたまま `banto-hub create-admin` で最初の管理者を作ってから起動します。ChronoGazer の OPC UA の記録（#1324 段 4）を試すときは、README の「OPC UA でつなぐ」のとおり、まず同じ PC の Hub の OPC UA（`opc.tcp://127.0.0.1:4840/`）から読んでください（平文・匿名のため、LAN へは出さない）。**配布物の検査和は Hub と ChronoGazer で別の一覧です**: `SHA256SUMS-hub.txt`（Hub の 6 点）と `SHA256SUMS-chronogazer.txt`（ChronoGazer のインストーラと 3 つの exe）で、それぞれのファイルを照合してください。

- ChronoGazer の自由トレンドの下書き（sessionStorage）の持ち主を、ログイン名から再利用されないアカウント ID（`identity.accountId`、`acct:<accountId>`）に替えました（#1260）。同じ名前で作り直したアカウントに前のアカウントの下書きが引き継がれません。`accountId` の無いアカウントは下書きを持たず、旧形式（`account:<ログイン名>`）の下書きと印は読まずに捨てます。
- banto を v10.2.0 に上げました（v9.1.1 から。Rust クレートと npm `@banto/*` とも。API・DB の migration の変更なし）。モーダル（Modal・Drawer・ConfirmDialog・コマンドパレット）が開いている間は外側が操作できなくなります（banto#1055）。
- Hub の `/tags` のタグ削除の取り消し: モーダル（コマンドパレット・ドロワー・確認など）を開いている間は猶予（6 秒）が止まり、閉じたら残りの時間から数え直します（banto#1059。取り消しのトーストは実行・取り消しまで残ります）。
- グリッドの列の絞り込みボタンの名前は、列によらず「絞り込み」になりました（banto#1035）。開いた後の絞り込みの dialog の名前は今までどおり「<列名>の絞り込み」です。
- **破壊的変更**: Hub の「試運転モード」を「ローカル管理モード」へ改名しました（#1389、互換の別名は残していません）。外部のクライアントは新しい名前に直してください。REST は `/api/commissioning/status`・`/api/commissioning/lock-down` が `/api/local-admin/status`・`/api/local-admin/lock-down` に、grant は `POST /api/auth/grant/commissioning`（`grants.commissioning`）が `POST /api/auth/grant/localAdmin`（`grants.localAdmin`）に、`/api/auth/identity` の `kind` と監査の `actor_kind` は `commissioning` / `grant:commissioning` が `localAdmin` / `grant:localAdmin` に、合成の actor id も `localAdmin` になりました。elev のアクションは `revert-to-commissioning` が `revert-to-local-admin` に、監査の action は `commissioning_revert` が `local_admin_revert`、resource は `commissioning` が `local_admin` になりました。MCP の書き込みツールの説明も「ローカル管理モード」の言い方に変わりました。設定の鍵 `commissioning.locked_down` は変えていないので、ロックダウンの状態は引き継がれます（ロックダウン済みの Hub がローカル管理モードへ戻ることはありません）。ローカル管理のセッションで開いていた `/tags` の dock の配置は既定に戻ります。旧い Bootstrap SDK（temp-scada の固定版など）と混ぜると、初回接続・無効なキーの再発行が止まります（有効な保存済みキーは使えます）。組み合わせと更新の順は `docs/hub/banto-hub-client-bootstrap.md` の「7.1 #1389 をまたぐ版の組み合わせ」。
- **ChronoGazer が OPC UA の接続で記録できるようになりました（#1324 段 4、#1403・#1404・#1405）。** 読み方は周期 Read（既定）か購読（`readMode = subscribe`）で、購読では `publishingIntervalMs`（既定 1000）・`samplingIntervalMs`（既定 500）を設定に出します。1 つの接続を周期の違う複数の収集グループが読んでも、登録したノードの和集合を 1 つの購読で監視し、並びの違う呼び出しの値は取り違えません。アドレスは Hub の `/tags` でコピーした `nsu=<Namespace URI>;s=<接続.グループ.タグ>` の形です。つなげるのは SecurityPolicy None・Anonymous（平文・匿名）だけで、画面に注意書きを出します。**string の記録項目は理由つきで断ります**（REST・MCP・Tauri の作成・更新で 422。記録は数値の時系列です）。ChronoGazer の README に「OPC UA でつなぐ」と、小さな現場向けの推奨の構成「PLC は Hub だけが読み、ChronoGazer は Hub の OPC UA から読む」を足しました（Hub の OPC UA サーバーは既定で無効なので、「設定 > 接続」で有効にします）。本物のサーバー（banto-opcua-server）相手の Rust の試験と Playwright の E2E（開発用 PLC `--protocol opcua`）で確かめています。
- Hub の `/tags` の見張りの窓を、OS の別ウィンドウへ出せるようにしました（#1281、#1398・#1399、デスクトップ版だけ。banto v11.0.0 の `banto-tauri-panel`）。見張りのパネルの ⧉ で別窓に出し、閉じると dock の既定の場所に戻ります。位置と大きさはパネルごとに覚えます。メインの窓の × はトレイへ隠すだけで見張りの窓は残し、アプリの終了で一緒に閉じます。別窓の通信は Hub の今の origin だけに限り、証明書の pin を付けられなければ窓を作りません。ブラウザ版では出ません。
- **Hub に管理画面からの手動書き込みを足しました（#1280、#1379・#1381・#1383・#1387）。** `/tags` の右ペインの「値を書き込む」から、管理者・編集者が確認のモーダルを経て 1 つのタグへ書けます。確認のときに読んだ書き込み先の識別子（`expectedTarget`）を送り、その間に接続・番地・型・スケーリングなどが変わっていれば何も送らずに 409 `write_target_changed` で確認をやり直させます。結果が分からないもの（`uncertain`）は自動で送り直しません。API キーでは使えず（403）、新しい口は `GET /api/tags/{id}/write-target`・`POST /api/tags/{id}/write` です。収集が止まっているなどで書けないあいだは理由だけを出し、書けるようになれば 3 秒以内に欄が出ます。
- **【互換を壊す変更】書込み監査（`hub_write_audit`）に口と操作者の列を足しました（#1280 PR1a、migration 0113）。** `channel`（`rest`・`grpc`・`mcp`・`admin_ui`、旧い行は `api`）と `actor_username`・`actor_id`・`actor_kind` が加わり、`api_key_id` は NULL を許します。`/api/write-audit/list` と `/api/log-feed` が `channel`・`actor_*` を返し、`/write-audit` に口・操作者の列と `tagId` での絞り込みを足しました。ローカル管理の grant の書き込みは、監査で組み込みの admin、`actor_kind` は `grant:localAdmin` になります。表を作り直すので、migration を適用した後は戻せません。
- ChronoGazer の LAN 設定の適用を、停止しきれない書き込みの残りを見るようにしました（#1401・#1402）。古い LAN の待受の停止後も残っている書き込みを追い、次の適用・終了でも同じ上限の中で待ちます。残っている間は求めの構成の待受を起こさず、広げる・同等の変更は失敗で前の設定に戻し、LAN を無効にするときは保存して成功、狭めるときは保存して閉じたままエラーにします（監査に `remainingWrites`）。LAN の待受から `PUT /api/settings/server` を送ると 403 になります（自分の要求を待ち続けるのを防ぐため）。
- banto を v11.1.0 に上げました（v10.2.0 から。Rust クレートと npm `@banto/*` とも。migration の追加なし。#1376・#1397・#1399 の段階的な更新）。既定のフォントに日本語のフォントが入ります（banto#1130）。書き込み系の要求（POST・PUT・PATCH・DELETE）は banto の層が別のタスクで最後まで走らせるので、ChronoGazer の自前の切り離し（`run_detached`）を外しました（#1400、見え方は変わりません）。
- Hub の `/tags` のドックの配置の読み込みに失敗したときは、既定に戻さず今の配置のままにしてトーストで知らせます（#1397、banto v11.0.0）。読み込みの途中に利用者が変えた配置は巻き戻りません。
- Hub の `/tags` のドック・見張りの保存を banto の口に置き換えました（#1393・#1394）。見張りの一覧は条件付きの書き込みで、同じ利用者の別のタブが先に書いていても上書きしません。ドックの配置の localStorage の写しのキーは `banto.dock.v2.<page>:<持ち主>` に変わり、**旧い写しは読みません**（配布後は同じアカウントの旧い版のタブを再読み込みしてから操作してください）。サーバー側のキー `hub.dock.v2.<page>` は変わりません。
- 画面の部品を banto に寄せました（見え方は変わりません）。狭い画面のドロワーと幅の監視（#1395）、ログ・見張りのパネルの表示判定（#1391）、トレンドの 9〜16 本目のペンの色（`--banto-chart-9〜16`、#1392。9〜16 を持たない古いテーマでの戻り先は 8 色目）、デモのトークンのメモリだけの保存（#1385）。
- 依存を更新しました。wasmtime を 51.0.1 に上げ、RUSTSEC-2026-0633〜0648 の勧告 13 件を直しました（#1388 で 51.0.0、#1405 で 51.0.1）。banto-opcua を v0.3.5 に上げました（購読に `monitor_more` で足すとき、前からの値を保ちます。banto-opcua#69）。dependabot の 7 本（GitHub Actions の Pages 系 3 つ、vitest・typescript-eslint・@sveltejs/kit・@sveltejs/vite-plugin-svelte・svelte・qrcode 0.15）もまとめて上げました（#1388）。

## v0.3.0-alpha.5 — 2026-11-30（参照用のタグ）

temp-scada などが crate を参照するためのタグ（`66fa1303`）で、配布物（インストーラ）は作っていません。版の表記は alpha.4 のままです（alpha.3 と同じ扱い）。alpha.4 の後の変更をすべて含みます。この版の実機確認は済んでいません（キオスク表示の窓は実際の窓で未確認）。

- キオスク表示の窓の部品 `crates/banto-kiosk-window` を足しました（#1333、Tauri 2 のプラグイン）。ループバックの URL だけを全画面で表示し、サーバーに届かなければ内蔵の「接続できません」の画面を出して、届くようになれば自動で戻します。全画面の出入り（抜ける判断はアプリ）、無操作での全画面への復帰（Windows）、単一起動、HKCU の Run による自動起動つきです。窓が落ちたときの再起動は OS のタスク・サービスに任せます。
- 派生アプリ向けに、PLC のワードの塊を信号ごとの `TagSpec` を作らずに読み、番地の範囲を文字列なしで確かめる口を足しました（#1334）。`banto-plc` に `slmp::address::check_word_span`（先頭番号から N 語がデバイス番号の範囲に収まるか。0 語・ビットのデバイスは誤り）と `format` の公開、`banto-driver-slmp` に `word_block_specs`（連続した U16 の `TagSpec` を、手で書いた番地と同じ `DriverAddress` で作る。1 回の要求の上限を越える長さはドライバが分けて読む）、`banto-broker` に `BrokerHandle::read_words`（`Vec<u16>` で返す。1 語でも誤りなら塊ごと誤りで、位置と元の `ItemError` を持つ `WordReadError`）を足しました。`word_block_specs` の語数は `MAX_WORD_BLOCK_WORDS`（8192）までで、超えると確保の前に誤りにします。分けて読んだ場合（SLMP は 480 語超）は同じ時点の値を保証しません。
- Hub の `/tags` の行のメニューに「OPC UA の NodeId をコピー」を足しました（admin のみ、#1324 段 2）。`nsu=<Namespace URI>;s=<接続.グループ.タグ>` を 1 行 1 件でコピーし、ChronoGazer の記録項目のアドレスに貼れます。string 型のタグは OPC UA に出ないので除きます。 Namespace URI の `%`・`;` は `%25`・`%3B` に符号化します。
- **【互換を壊す変更】Hub の OPC UA で、数値のタグを元の型のまま公開するようにしました（#1324 段 2、banto-opcua ADR-0007・ADR-0008）。** PLC の接続の PLC タグでスケーリングを掛けないものだけ、元の型（i16 なら Int16、f32 なら Float など）で出します。スケーリング付き・計算・内部・push・hub のタグの数値は今までどおり Double（小数や型の範囲外の値が Bad にならないように）、bit は Boolean です。i64・u64 も Double のままです（現在値の経路が f64 なので、2^53 を超える整数は精度が落ちるため）。クライアントから見た DataType が変わります（今までは数値が全部 Double）。タグのコメント・単位・スケーリングの工学値の範囲を Description・EngineeringUnits・EURange に出します。string は今までどおり出しません。
- banto-opcua を v0.3.4 に上げました（#1332）。Hub の OPC UA は今までどおり SecurityPolicy None / Anonymous のエンドポイントだけを開きます（v0.3 の既定の署名・暗号化のエンドポイントは開かず、Phase 3 で扱います）。値の型（bit は Boolean、数値は Double、string は公開しない）は変わりません。RSA の依存が 0.10 に上がり、`deny.toml` の RUSTSEC-2023-0071 の除外を外しました。v0.3.3 は信頼の一覧の移行（`TrustList::migrate`）が `pki/trusted/`・`pki/rejected/` の利用者に読めない印を開いて `PermissionDenied` で起動に失敗した（tyaro/banto-opcua#64）ので、直った v0.3.4 にしました。
- **Hub の `GET /api/v1/status` に、設置ごとに変わらない Hub の id `hub_id` を足しました（#1295）。** 設定 DB（`settings` の `hub.id`）に UUID v4 を最初の起動で 1 度だけ作ります。DB を作り直すと変わり、`hub.id` の入ったバックアップから戻すとその DB の id に戻ります（この版より前のバックアップや、設定パッケージから作り直した DB は新しい id になります。同じバックアップを別の機械に戻すと同じ id の Hub が 2 台できます）。id は設定 DB の系譜の印で、設定の時点は表しません。`revision`・`run_id` も再起動で数え直すので時点の代わりにならず、消費側は再接続のたびに今のカタログでタグの割り付けを照合してください。壊れた値があると起動を止めます。MCP の `get_server_status` にも載ります。
- banto-tagclient の `HubStatus` に `hub_id: Option<String>` を足しました（#1295）。古い Hub は返さないので `None`（「分からない」で、「別の Hub」ではありません）。保存した値と同じ Hub かを判定するためだけに使います。
- banto を v9.1.1 に上げました（API の変更・migration なし）。Hub のドックのタブの帯が狭いときに、タブが縮んで題名が省略記号（…）になります（banto#986）。全文はタブにマウスを載せると出ます。
- banto-tagclient の購読が、Live（と Unbound の待ち）の間に接続の生存を見張るようにしました（#1294）。最後の受信から 10 秒で `{"op":"ping"}` を送り、5 秒のうちに何も受信が無ければ接続を切って今までの再接続（backoff）に乗せます。`RestClient::with_liveness(ping_interval, pong_timeout)` で変えられます（100ms〜1 時間に収めます）。分かるのは接続の生存だけで、配信の抜けは見分けません。
- **Hub の TLS の口（8723）の通常の停止で、接続の終わりを待つ上限を 5 秒から 3 秒に戻しました。** 証明書の更新・失効での作り直しのたびに 5 秒待っていたのを、banto v9.1.0 の `RunningServer::stop_within`（banto#980）で選べるようにしたものです。平文の 8722 は 5 秒のままです。あわせて、作り直しの世代をまたぐ書き込みの台帳を、自前の実装から banto の `WriteLedger`（banto#981）に置き換えました（終了で全部の口の書き込みを止めてから、残りを同じ上限で待つ動きは変わりません）。
- **【互換を壊す変更】banto-tagclient の書込みの誤りを詳しく読めるようにしました（#1293）。** `Error::write_detail()` が `WriteErrorDetail`（Hub の理由の `code()`・監査の `audit_id()`・`correlation_id()`）を返します。機密は持たず、`code` は `[a-z0-9_]` の 1〜64 文字のときだけ、`correlation_id` は送った値と一致するときだけ採ります。502 `write_failed`（書込みは成立しなかったと確定。機器へ送ったかどうかはこのコードでは区別しません。PLC のセッションが無いときなど、何も送らずに返すこともあります）は `ErrorKind::WriteRejected` から新設の `ErrorKind::WriteFailed` に移りました（`WriteRejected` は「送る前に断った」だけ）。temp-scada など利用側の移行の条件: `WriteFailed` を「失敗（成立しない）」、`WriteUncertain` を引き続き「結果不明」として扱い、失敗の行にも返った `audit_id` を残してください。知らない kind を結果不明に落とす今の実装のまま依存だけ上げると、確定した失敗が「結果不明」に変わります。`Error` は `Copy` でなくなりました（`Clone` のまま。`kind()` は `&self`）。
- **【互換を壊す変更】banto を v8.0.0 に上げました（#1331・#1338）。DB は作り直しで、移行はありません。** v8 より前の DB（alpha.4 までの Hub・ChronoGazer の DB）は起動時に断られます。Hub のタグ・接続・収集グループ、ChronoGazer の表示グループ・ペン・自由トレンド・記録計の設定は消えるので、入れ直してください。Hub の記録（`profiles/<id>/data`）は DB の外に残り、DB を作り直すと同じ鍵で追記が続くので、DB と一緒にデータディレクトリも退けてください。初回セットアップの画面・`POST /api/auth/setup`・`BANTO_ALLOW_SETUP` は無くなりました。**Hub の最初の管理者は、サービスを止めて `banto-hub create-admin --username <名前>` で作ります**（パスワードは標準入力か端末で入力し、1 回の実行で管理者・ログイン必須・ローカル管理口のロックダウンまで済みます。手順は `docs/hub/banto-hub-operations.md` の「最初の管理者」）。新しい DB の Hub は、`create-admin` まで loopback の bind でしか起動しません。ChronoGazer は、migration の記録の表を `_sqlx_migrations` に戻し（旧い表名の DB は断ります）、デスクトップの localDesktop の grant を「ログインなし = 組み込みの admin」に寄せ、REST の初回セットアップを消しました。
- **【互換を壊す変更】ChronoGazer の履歴の保存先に世代の印を付けました（#1338）。** 新しい DB の最初の起動で世代 id を `data.store_generation` に書き、保存先に印のファイル `.chronogazer-store-generation` を置きます。印の無い中身のある保存先や別の世代の保存先には何も書かずに起動の窓で止まります。既定の保存先は `./data/history` に変わり、旧い履歴のファイルは残りますが新しい版は読みません。DB を作り直すと世代が替わるので、保存先を選び直してください。予約のリストアは、適用の前に今の DB と予約のファイルを読み取り専用で確かめ、旧形式なら当てずに止まります。
- banto を v9.0.0（#1341）、v9.1.0（#1346）、v9.1.1（#1348）に上げました。Hub の `/tags` の編集モードで、タッチ・ペンのタップでもセルの編集が始まります（banto の `editOnTap`）。`/tags` の行の右クリックは BantoGrid の `onRowContextMenu` に替え、ContextMenu キー・Shift+F10 でも「見張りに足す」を開けます（#1340）。banto v7.9.0（#1265）は Hub のドック部品を取り込むための上げです。
- **【互換を壊す変更】Hub のタグモニタ `/monitor` を `/tags` に吸収し、ルートを消しました（#1255・#1279）。** 転送は置いていないので、`/monitor` を指すブックマークは使えません。メニューは「タグ」1 つです。確認の行き先は `/tags?target=…&focus=…` で、該当の行を強調します。値・品質が変わった行は 700ms 強調します。
- Hub の `/tags` に現在値・品質・時刻の列を足しました（#1271）。値の購読は、ツリーで選んだ範囲です。
- Hub の `/tags` に、タグの値を見張る窓を足しました（#1254・#1282）。既定は閉じた浮動の窓で、「見張りに足す」（ツールバーと行のメニュー）で足し、1 つの窓に 100 タグまでです。一覧は利用者ごとにサーバーへ保存します（`hub.watch.v1`）。別の OS ウィンドウに出せるのは alpha.6 の節の項目です。
- Hub の `/tags` の枠を、banto のドック（`@banto/dock-svelte` の `ThreePaneDock`）に載せ替えました（#1268・#1269）。ツリー・属性などを隠す・浮かせる・並べ替える・「既定に戻す」ができ、配置は利用者ごとにサーバーへ保存します。右の編集ペインは据え置きで、配置を変えても未保存の入力は消えません。狭い幅は部品の狭い表示に任せ、ツリーは左端の帯から引き出します。
- Hub に、下のログのパネルと取得の口 `GET /api/log-feed` を足しました（#1253・#1267・#1270、migration 0112）。接続の切断・再接続、書込みの監査、操作と認証の監査を混ぜて返します（画面のセッションだけ。API キーでは使えず、管理者未満は接続の行だけ。API キーの名前・ID・接続元は返しません）。パネルは画面に出ている間だけ 5 秒おきに読みます。ドックの配置の保存のキーは `hub.dock.v2.<page>` に変わり、旧い配置は読みません。
- **ChronoGazer に自由トレンドを足しました（#1207・#1231、#1252・#1257〜#1261）。** 表示グループとは別に、ペンの組を名前をつけて保存できます（`/free-trends`。ペン 16 本・保存 200 件まで、時間窓・色・属性つき）。作成は viewer 以上のアカウントとローカルのデスクトップ、変更・削除は作った人か editor 以上です。**ログイン不要モード・閲覧公開・API キーは書けず（403）、OpenAPI の書き込み 3 操作は API キーで使えません。** 監視の画面から「この組を自由トレンドとして保存」で表示グループの組を写せます。migration 0109 が加わります。
- ChronoGazer の監視のトレンドを、過去へのパン・縮小と「最新へ」を持つハイブリッド（リングバッファ＋履歴の読み直し）にしました（#1242・#1243）。表示グループのペンは 16 本、グループは 36 件まで（今まで 8 本・16 件）に増え、9〜16 本目の色枠が加わりました（#1244、migration 0104）。期間の CSV・日報は 8 本までの選択です（9 本以上のグループでは出す 8 本を選びます）。
- ChronoGazer の表示グループに、「束」（グループを束ねる任意の名前、50 文字まで）を足しました。監視画面は束があれば束 → グループの順に切り替えます（#1245、migration 0105）。
- ChronoGazer の表示グループのペンに、線種・線幅・マーカーなどの属性（#1246・#1247、migration 0106・0108）、管理線（HH・H・L・LL。既定は無効、越えた区間の線の色替え。#1248・#1249、migration 0107）、bit のペンの帯と True / False の表示（#1250）、カーソル A・B と凡例の値・差・時間の差（#1251）を足しました。管理線はペンの上書き → タグのしきい値の順で決まり、凡例で選んだ 1 ペンのしきい値の帯は無くなりました。**外部クライアントが表示グループのペンを `tagId`・`colorSlot` だけで送り直すと、属性・管理線・bit の表しは既定に戻ります。**
- 共通トレンド部品 `packages/trend` を trend-v0.2.0 に上げました（#1275〜#1278）。ペンの色を CSS の色で直接渡せ、観測点の系列と帯の欠測、時刻の区間の帯と印を描けます。
- **ChronoGazer の接続の種類に OPC UA が出ました（#1324 段 3、#1356・#1357）。** 共有のドライバ `banto-driver-opcua`（クライアント。品質と時刻つきで読む `read_batch_detailed`）を組み込みのドライバに登録し、接続の画面に平文・匿名のみの注意を出します。記録の経路はこの版では未接続で、記録できるのは alpha.6 の節からです。
- 収集が品質つきで読むようになりました（#1355・#1358・#1359）。値つきの Uncertain（OPC UA）は、表示は値つき・品質は Stale・記録は値なしになります（しきい値判定はしません）。値が有限でない Uncertain・文字列・タグの誤りは Bad です。OPC UA 以外のドライバの動きは変わりません。
- 収集の現在値に機器の時刻（OPC UA の SourceTimestamp。無ければ採取の時刻）を載せ、Hub の `source_time_ms` に出します（#1361）。記録は今までどおり周期の時刻です。
- 開発用に、筋書きで動く模擬 PLC `banto-plc-sim`（#1351）と、筋書きの評価部 `banto-scenario`（#1350、temp-scada から移したもの）を足しました。
- `banto-tstore` が、スキーマを作れなかった日のファイルを残さず、空のファイルにはスキーマを作り直すようにしました（#1305）。収集グループのタグは 1999 本までで、登録の時点で断ります（#1307）。
- 依存の更新: url 2.5.9（RUSTSEC-2026-0592、#1302）、cookie 0.18.3（RUSTSEC-2026-0594、#1326）、libsqlite3-sys 0.40.0（RUSTSEC-2026-0459 の除外を外した、#1337）、dependabot 9 本と prettier-plugin-svelte 4.2.0 の整形（#1299）。
- ブラウザで触れるデモ（GitHub Pages、Hub と ChronoGazer の `/tags` などの模擬）と、CI の整理（画面だけの変更で Rust を飛ばす、doctest の分離など）を入れました。製品の動きは変わりません（#1297〜#1322）。

## v0.3.0-alpha.4 — 2026-11-20（アルファ）

alpha.2 の次の配布物です。タグ `v0.3.0-alpha.3`（2026-11-19、`6a08efbb`）は temp-scada の `banto-tagclient` の参照先としてタグだけを付けたもので、版の表記は alpha.2 のままでした。この版はその内容（`capabilities` を含む）と、その後の ChronoGazer の変更を含みます。DB マイグレーションは Hub の 0111（書込み監査の 2 列）と、両アプリの 0013（banto の権限の表）が自動で当たります（前進のみ）。この版全体の実機確認は済んでいません。

- **Hub の `GET /api/v1/status` に `capabilities` を足しました（#1223）。** 書込みの契約（#1177）に対応した Hub は `"write_contract_v1"` を返します。`banto-tagclient` に `RestClient::fetch_status` と `HubStatus::supports_write_contract` を足し、欄の無い古い Hub は「未対応」と判定します。SCADA は書き込む前にこれで確かめます。
- 依存の wasmtime を 50.0.2 に上げました（RUSTSEC-2026-0566〜0573）。
- ChronoGazer に「ヒストリカル」画面（表示グループと期間を選んで過去のトレンドを見る。期間は 31 日まで、拡大・縮小・パンで読み直す）、期間の CSV 出力（生の値と、間隔で揃えた値）、「日報」ページを足しました（#1207）。トレンドの描画は共通の部品 `packages/trend` にし、監視画面のトレンドもこの部品に置き換えました（#1231）。
- 依存の banto を v7.6.0 から v7.8.0 に上げました（#1215）。migration `0013_user_permissions`（banto v7.7.0 の権限の表）を Hub と ChronoGazer の `migrations-sqlite/` に写しました（起動時に自動適用、前進のみ）。UI 設定の書き込みのキーごとの直列化は banto の `createHttpUiSettings`・`createTauriUiSettings` に寄せ、Hub の `serializedUiSettings.ts` を外しました。ChronoGazer のデスクトップ版は `getSessionRevision` を渡し、利用者が替わったときに控えた書き込みを捨てます。

- **【互換を壊す変更】banto-tagclient の `RestClient::write_tag` を、SCADA 向けの書込み契約に合わせました（#1202、#1177 の契約）。** 署名は `write_tag(external_name, value, options: WriteOptions) -> Result<WriteReceipt>` になりました（戻り値は `()` から変わります）。`WriteOptions` で `correlation_id`・`on_behalf_of` を渡せ（Hub と同じ規則で送信前に検証し、不正なら `ErrorKind::InvalidWriteOptions` で何も送りません）、`WriteReceipt` で `audit_id`・`correlation_id` を受け取れます。`RequestedValue` に `Text(String)` を足したため `Copy` ではなくなりました。エラーは応答の `error` コードでも分類します: 403 `key_tripped` は `KeyTripped`、502 `write_uncertain`・500 `internal`・コードの読めない 502・送信後のタイムアウトや切断は新設の `WriteUncertain`（届いたか不明。自動の再送はしません）、502 `write_failed` は `WriteRejected`、500 `audit_write_failed` は `Transport`。503 は Hub のコード（`writes_disabled`・`collection_not_running`）のときだけ `WriteUnavailable`、コードの無い 503（プロキシ）・504・その他の 5xx は送っていないと保証できないので `WriteUncertain`。
- **write-audit 画面と監査の一覧 API（`POST /api/write-audit/list`）に、`operatorClaim`（要求の `on_behalf_of`）と `correlationId` を出すようにしました（#1201 PR2b、#1177 の契約の 2・3）。** 一覧のキー名の下に「申告: …」、詳細に「操作者（申告）」「相関 ID」を表示します。`operatorClaim` は呼出側の自己申告で、Hub は確かめません。運用ガイドに、SCADA の端末へ読み用・書き用の 2 本のキーを発行する手順を足しました。
- **【互換を壊す変更】Hub の書込みで、送ったあとで結果が分からないもの（監査の `uncertain`）の応答を、502 `write_failed` から 502 `write_uncertain` に分けました（#1201 PR2a、#1177 の契約の 4）。** `write_failed` は送って失敗が確定したときだけです。gRPC は `uncertain` が `UNAVAILABLE` から `UNKNOWN` に変わります（`UNAVAILABLE` は再試行してよい合図のため）。MCP・バッチの各項目の `error` も同じコードになります。ステータスは 502 のまま、本文の `audit_id`・`correlation_id` と metadata `audit-id`・`correlation-id` も同じです。自動の再送はしない契約です。
- **Hub の単票の書込みに、呼び出し側の突き合わせ用の `correlation_id` と、名乗る操作者の `on_behalf_of` を足しました（#1201 PR1、#1177 の契約の 1・2）。** REST `POST /api/v1/values/{tag}`・gRPC `WriteValue`・MCP `write_tag_value` で共通です。`correlation_id` は 1〜64 文字の `[A-Za-z0-9._:-]`、`on_behalf_of` は 1〜128 文字で制御文字不可（前後の空白はそのまま）。形が合わなければ 422 `invalid_correlation_id` / `invalid_on_behalf_of`（gRPC は `INVALID_ARGUMENT`）で、監査に残さず PLC へも送りません。空文字列は不正です。監査表 `hub_write_audit` に `correlation_id`・`operator_claim` の 2 列を足しました（migration `0111`、NULL 可）。`operator_claim` は**自己申告**で、認証された主体ではありません。定義上の拒否（`rejected`）の集約行には窓の最初の要求の値だけが残ります。バッチ書込みはこの 2 列が NULL のままです。
- **書込みの成功応答に `audit_id`（監査の行の id）と、受けたときだけ `correlation_id` を足しました。** gRPC は `WriteValueResponse` の `audit_id`・`correlation_id`、MCP は結果の JSON です。PLC へ送った後の失敗（502 `write_failed` など）は、REST のエラー本文・MCP のエラー本文に `audit_id`（と受けていれば `correlation_id`）が付き、gRPC は Status の metadata `audit-id`・`correlation-id` に載ります。送る前の拒否には `audit_id` は付きません。
- **Hub の接続名・収集グループ名に `.` を使えなくしました（2026-11-12 オーナー決定、#635 の続き）。** 外部名 `接続.グループ.タグ` を最初の 2 つの `.` で一意に分けられるようにするためです（タグ名の `.` は引き続き使えます）。作成と `.` を含む名前への改名は、REST・未適用キューの適用・MCP・画面のどれも `name` の入力エラーで断ります。**既存の DB の `.` を含む名前はそのまま動き**、起動・一覧は拒否せず、名前を変えない更新（他の項目の編集）も通ります。設定パッケージの取り込みは、新しく作る接続・グループの名前に `.` があると名前を示して書き込む前に断ります。`banto-tags` の規則なので ChronoGazer の接続・グループにも同じく当たります。
- ChronoGazer の画面名を「タグ設定」→「記録」、「グループ設定」→「表示グループ」に改めた（#1179 PR4a、2026-11-17 オーナー決定）。URL（`/tags`・`/groups`）と API は変えていない。
- ChronoGazer の「記録」ページを、HUB のタグページと同じ 3 ペイン（左ツリー＝接続先 → 収集グループ、中央タブ＝「記録項目」「設定」、右＝記録項目の詳細・作成フォーム）にした（#1179 PR4b）。選んだ対象とタブは URL（`?target=…&tab=settings`）に残る。記録項目の追加は収集グループを選んでいるときだけ。API は変えていない。
- ChronoGazer の「表示グループ」ページを、「記録」ページと同じ 3 ペイン（左＝表示グループの一覧、中央タブ＝「ペン」「設定」、右＝選んだペンのタグと色）にした（#1179 PR6a、2026-11-18）。選んだグループとタブは URL（`?group=<id>&tab=settings`）に持つ。タグの選択は従来どおり登録済みの記録項目から（Hub のカタログからの選択は次の PR）。

## v0.3.0-alpha.2 — 2026-11-06（アルファ）

- Windowsサービス登録時に削除保留状態を前後で確認し、削除保留・判定不能を登録成功として扱わない。通常のPRESHUTDOWN設定失敗は警告のまま維持する。

## v0.3.0-alpha.1 — 2026-11-01（アルファ）

R2b-7（#827・#828・#829・#830・#842 と文書・版の更新）。接続の保存と公開 API をドライバの `settings` に揃えました。**旧い平らな接続入力とは互換性がありません。** 設定パッケージは `schemaVersion: 3` のままです。DB マイグレーションは 0108（API キーの削除）・0109（書込み監査の「拒否」）が加わります。ChronoGazer 自身の版は 0.1.0 のままです。2026-10-25 以降の変更（下の各項目）も含みます。このタグはタグだけを付け、配布物のリリースは作りません。SCADA 側（tyaro/temp-scada）の `banto-tagclient` の参照先として付けるタグです。この版全体の実機確認は済んでいません。

### 変更

- **Hub の MCP 接続ツールを REST と同じ形にしました。** `create_connection`・`update_connection`・`test_connection` は `settings` を受け、`list_connections` も REST と同じ接続を返します。`update_connection` の `settings` は丸ごと置き換えで、秘密のキーだけ省略時に保存済みの値を保ちます。従来の直下の `host`・`unitId` などは受けません。`list_drivers` でドライバの設定スキーマを取得できます。
- **接続の項目エラーを `settings.<key>` に揃えました。** ドライバの欄名はスキーマの snake_case です。`push` の入れ子はその場所を返します。ホスト提供の `postgres` 接続の旧い検証は R2b-8 まで残ります。
- **ChronoGazer の接続の REST・Tauri・画面を `settings` の形にしました。** ドライバの一覧に基づくフォームを使い、保存時のアドレス検証は `banto-tags` のレジストリに揃えました。`hub` 接続は専用の許可口で扱います。既存タグの自動移行は行いません。
- **`banto-tagclient` が、同じ世代の catalog・Binding の解決結果・現在値を 1 つの snapshot で返すようになりました（#682、SCADA 向け）。** `TagClientState::snapshot()` は `GenerationSnapshot`（`generation`・catalog・解決結果・値）を返し、`current()` は従来の型のままです。`UnresolvedBinding` に `reason`（今は `NotInCatalog`）が付きます。
- **要求した Binding の一部が catalog に無くても、購読を止めず、解決できた名前だけで `Live` になります。** 以前は 1 件でも未解決だと rebind と backoff を繰り返していました。重複・空・不正な綴りは従来どおり全体の失敗です。
- **全件が未解決のときは、新しい接続状態 `Unbound` で待ち、タグが作られたら自動で再解決します。** WS は張りますが `subscribe` は送らず、ping と catalog の取り直しで待ちます。このとき `current()` は `None` です。
- **Hub の catalog / values の応答は、タグの一覧と revision を 1 回のロックで読みます（#984）。** commit が挟まって（旧タグ一覧、新 revision）の応答になる競合を防ぎます。プロトコルは変わりません。
- **WASM ドライバの対応を広げました。** FC3 の読取り、独自アドレス文法、署名済みゲストの起動時登録、文字列タグ（読取り・書込み）、UDP、SLMP の 3E フレームと範囲書込み・ワード内ビット書込み、Modbus の FC15・FC22 を受け入れます。実機の確認結果は `apps/banto-hub/host/tests/t12_wasm_live_917/README.md` にあります。
- **失効した API キーを削除できます（`DELETE /api/api-keys/{id}`、admin）。** 削除後も書込み監査にキーのプレフィックスを残すので、同じ名前を作り直しても見分けられます（マイグレーション 0108）。
- **書込み監査に、定義上の拒否（書込み不可・タグなし・スコープ外・タグ無効）を「拒否」として残します。** 同じキー・タグ・理由の拒否は一定時間に 1 行へまとめます（0109）。応答を失った書込みは「結果不明（uncertain）」で残し、確認読みの不一致は `VerificationFailed` として分けます。
- **OPC UA の鍵と証明書を profile の中（`opcua/pki`）に保存して使い回します（#943）。** 起動のたびに作り直しません。置き場の ACL が広いと鍵を作らず起動を失敗にします。
- **一括書込み（`/api/v1/values/batch`・MCP `write_recipe`）は 1000 件までです。** 書込み監査などの時刻はローカル時刻で表示します。タグに任意のコメントを付けられます。
- **ChronoGazer の全利用者向けインストーラを追加しました（#392 B3-4）。** インストール先は `C:\Program Files\ChronoGazer` に固定し、ファイルの前に所有者と ACL を戻します。更新時はシェルに `--quit-for-update` で正常終了を頼み、サービスの停止・再開は共通の部品を使います。Hub のインストーラにも同じ固定・ACL の戻し・停止の時間切れを当てました（#973）。Program Files の外の `banto-hub.exe` は、`service-install` と自動起動に登録しません。
- **Hub の `SHA256SUMS.txt` は BOM なしの UTF-8・LF です。** 配布のビルドは出力先に前回の残りがあれば止まります。
- **内部**: `banto-tags` の接続の平らな読み取り欄と `flat_view`、`banto-collect` の旧アドレス検証と通常の `banto-plc` 依存を撤去しました。ホスト接続とテストのための平らな書き込み入力は残ります。
- **内部**: Hub の `CollectorManager::rebuild` を削除し、試験は `commit_catalog` + `apply_run` を使います（#958）。wasmtime を `=50.0.1` に固定しました（RUSTSEC-2026-0422〜0424）。`pulldown-cmark` の更新などの依存の更新、WASM 試験の CI 分離、flaky な試験（Sink の bridge_parity、ingest）の待ち方の修正があります。

### 修正

- **ChronoGazer の画面の loopback 判定をサーバーと同じ範囲にしました**（`127.0.0.0/8`・IPv4 に対応づけた loopback）。サーバーの設定の PUT は、lock を待つ間に失効したトークンでは保存しません（#941）。
- **Sink の DB 操作に期限を設け、結果不明の行を再送します。** overflow 中の未送信行は ACK しません（#882・#883）。Sink の loopback 接続先は証明書 pin 付き TLS で検証します。
- **昇格 exe の探索はシェルの隣に限定しました。** ChronoGazer のサービスの `data.dir` はデータルート配下に制限し、保持期間の掃除はハンドル基準にしました。
- **狭幅のサイドバーを閉じたときのフォーカスを ☰ に戻し、折りたたむボタンをサイドバー側に移しました。**

## v0.2.0-alpha.39 — 2026-10-24（アルファ）

R2b-6（接続設定とアドレス補助をドライバのスキーマ・記述子から組み立てる。#810〜#819 と docs・版）。詳細設計は [docs/hub/driver/banto-hub-driver-ui-design.md](docs/hub/driver/banto-hub-driver-ui-design.md)。**DB の形は変えていません**（マイグレーションはありません。alpha.38 の DB をそのまま開けます）。**REST（接続の API）と設定パッケージの形は変わります**（下の「変更」。使用者がまだいない前提で、旧い形は受けません）。MCP の形は変えていません（平らな形のまま。R2b-7 で見直します）。タグ・リリースの扱いは alpha.37 と同じです。

### 変更

- **接続の画面を、ドライバのスキーマから組み立てるようにしました。** プロトコルを選ぶと、そのドライバが宣言した欄（ホスト・ポート・局番・ワード順・CPU 種別など）が出ます。欄の確かめ（範囲・必須・選択肢）もスキーマに従います。プロトコルごとの Svelte の分岐と TS の写しは消えました。新規作成の既定は一覧の先頭（SLMP）です。
- **`/api/plc-connections` と `/api/plc-connections/test` が `{ protocol, settings }` の形になりました。** 接続の欄は `settings` の中に入り、キーはドライバのスキーマの snake_case になります（`host`・`port` は名前のまま、`unitId` → `settings.unit_id`、`wordOrder` → `settings.word_order`、`cpuType` → `settings.cpu_type`。旧い camelCase のキーは「このドライバの設定に無い欄です」で断ります。破壊的変更）。`settings` は丸ごと置き換えです（省略した欄は既定に戻ります）。秘密の欄は、省略 = 保つ、空文字 = 消す、文字列 = 置き換え、です。作成時に必須の秘密の欄が欠けていると「必須です」で断ります。
- **`GET /api/drivers` を追加しました。** 機器のドライバごとの設定スキーマ・対応するデータ型・アドレスの説明を返します（viewer 以上）。
- **データ型の可否をドライバの宣言に従わせました。** 宣言に無い型は、アドレスの解析の前に `dataType` の欄のエラーで断ります。Modbus では 64bit 型が使え、SLMP では断られます（string は SLMP だけ）。タグ画面のデータ型の選択肢も同じ宣言から出ます。
- **`POST /api/tags/offset-addresses` を追加し、`parse-addresses` の応答に `index` を足しました。** 連続登録・オフセットコピー・構造体登録のアドレスの計算は、この API で行います。オフセットコピーでワード内ビット（`D100.5`・`400001.3`）を進めると、ワードだけが進み、ビットの位置は保たれます（`D100.5` + 1 は `D101.5`）。
- **Modbus は、占有の末尾が 65535 を超えるアドレスを断ります**（`offset + ワード数 - 1 > 65535`。保存の経路も同じです。SLMP は alpha.37 までに対応済みです）。
- **設定パッケージを `schemaVersion: 3` にしました。** 接続は `{ name, protocol, enabled, simulation, settings }` で持ち、秘密は書き出しません（取り込んだ後に秘密を設定し直します）。`schemaVersion: 2` 以下は読み込めません。今の banto-hub で書き出し直してください。
- **連続登録とアドレスの説明を改善しました。** アドレスの説明・placeholder はドライバの記述から出ます（Modbus のグループに MELSEC の説明が出なくなりました）。Modbus の連続登録の開始番号の既定は `400001` 形式になります。連続登録の「書き込み可」は、グループの既定（`defaultWritable`）に従います。
- **内部**: `slmpDeviceTable.ts` と、プロトコル別のアドレス・データ型の TS の表を削除しました。`banto-driver-api` と `banto-driver-conformance` は 0.3.0（設定スキーマ・対応する型・ワード単位のオフセットの追加と適合テスト C17〜C22。crates.io へは未公開）。

## v0.2.0-alpha.38 — 2026-10-24（アルファ）

R2b-5（シミュレーションを値の層へ。#805〜#808 と docs・版）。詳細設計は [docs/hub/driver/banto-hub-driver-sim-design.md](docs/hub/driver/banto-hub-driver-sim-design.md)。**DB の形は変えていません**（マイグレーションはありません。alpha.37 の DB をそのまま開けます）。MCP・設定パッケージの形も変えていません。REST は下の「変更」の削除 2 点だけです。タグ・リリースの扱いは alpha.37 と同じです。

### 変更

- **`simulation = true` の接続は、ワイヤのシミュレータ（ソケット）を使わず、値の層で値を返します。** 接続ごとに値の表（`SimDevice`）を持ち、broker の共有セッションがそこから読み書きします。ポートを待ち受けないので、ポートの競合や起動の待ちがありません。
- **文字列タグと、先頭 16 番地の外のタグも、シミュレーションで動く値を返します。** 従来は 16 番地の窓の外や文字列タグは動きませんでした。ビットは反転、整数と浮動小数はランプ、文字列は時間で変わる文字列です。
- **シミュレーションの書き込みは、書いた値を読み戻します（held）。** 実機と同じく、型の範囲外・NaN・長すぎる文字列などは、その項目だけ拒否されます。書き込みの関門・監査は実機の接続と同じ順です。
- **「値が動かないタグ」のカバレッジのプリフライトを削除しました。** 全タグが動くので判定が要らなくなりました。Hub の `GET /api/collection/simulation-coverage` と、ChronoGazer の `GET /api/simulation-coverage`・Tauri コマンド `simulation_coverage_list`・タグ画面の「値が動かないタグ」の一覧（#413）がなくなります。`simulation: true` のバッジと「値は記録されません」は残ります。
- **内部**: `banto-collect` のワイヤのシミュレータ起動（`simulation.rs`）を削除し、ランプ波つきのシミュレータは `banto_plc::ramp`（テスト・`dev_plc` 用）に移しました。broker の接続の指紋にシミュレーションの印を含めます。`banto-driver-engine` は 0.2.0（`sim` の追加。crates.io へは未公開）。

## v0.2.0-alpha.37 — 2026-10-23（アルファ）

R2b-3（I/O の一本化。#787〜#800 と docs・版）。詳細設計は [docs/hub/driver/banto-hub-driver-io-design.md](docs/hub/driver/banto-hub-driver-io-design.md)。**DB の形は変えていません**（マイグレーションはありません。alpha.35 の DB をそのまま開けます）。REST・MCP・設定パッケージの形も変えていません。版の番号 alpha.36 は、alpha.34 の実機の確かめで直しが要る場合のために空けていましたが、使っていません（2026-11-02 オーナー決定で alpha.34 のタグは付けないことになりました）。

### 変更

- **Modbus TCP と SLMP の通信を、共通の通信エンジン（新しい公開 crate `banto-driver-engine`）の上に一本化しました。** Hub の読み書き・収集・接続テストも、ChronoGazer の収集も、同じエンジンを通ります。ドライバはバイト列を組んで解析するだけで、送受信・分割して届く応答の組み立て・時間の上限はエンジンが持ちます。応答が時間内に返らないときは、受信バッファを捨てて接続を閉じ、次の要求は新しい接続で行います（遅れて届いた応答を次の要求の答えと取り違えません）。
- **ChronoGazer の収集も Hub と同じ broker の共有セッションで読みます。** PLC との接続・切断・復帰の出来事（`plc_disconnected` / `plc_reconnected`）の出方が Hub と同じになります。保存時のアドレスの規則は R2b-7 まで従来のままです。
- **SLMP の 4E フレームを `banto-driver-slmp` が自前で組みます**（`tyaro/slmp` の通信は使いません）。Q 系・R 系のフレームの違い、ワード内ビットの書き込み（読んでから書き戻す）の各段の拒否・確認の不一致の扱いは、従来と同じ振る舞いをテストで固定しています。
- **アドレスの上限をまたぐタグは、そのタグだけが Bad になります。** Modbus の 0xFFFF をまたぐ複数レジスタのタグ、SLMP の番号の上限をはみ出すタグが、読み取りの計画全体や接続を壊しません。
- **接続テスト**は、保存済みの接続で broker の共有セッションが張られていれば（収集中など）そのセッションで 1 点を読み、2 本目のソケットは張りません（同時接続を 1 本しか受けない PLC があるため、従来どおり）。使えるセッションが無いときは、エンジンの 1 回きりの接続（ハンドシェイクとドライバの 1 点の読み取り）で行います。接続の時間切れは `timeout` として返します。
- **シリアル（COM ポート）接続はまだ使えません。** エンジンにシリアルの通信路（線の設定・ポート名の許可リスト・フレーム間の無音）は入りましたが、時間切れの後の線の同期・Modbus RTU のドライバ・接続の保存での受け口が未実装で、broker はシリアルの接続を断ります。続きは Issue #803 です（2026-10-23 のオーナー判断で後回し）。
- **内部**: `HostBound`・`DriverTable`・`DialFn`・`PlcClient` / `PlcWriteClient`・`ModbusTcpClient` / `SlmpClient`・`default_client_factory`・`ClientProtocol` と、`banto_plc::Address` への橋を削除しました。broker の要求の型は `TagSpec` / `WriteItem`、ダイヤルは `DriverRegistry` の `Frame` の項目から行います。`banto-driver-api` は 0.2.0、`banto-driver-conformance` は 0.2.0、`banto-driver-engine` は 0.1.0（いずれも crates.io へは未公開。「何が壊れ、どう直すか」は各 crate の CHANGELOG）。
- 書き込みの安全（関門の順・監査の先書き・1 回の論理書き込み = 1 ジョブ・書き込みの間に他の要求を割り込ませない）は変えていません。

### 修正

- `banto-hub-sink` を単体でリリースビルドすると落ちるのを直しました（#794。sqlx の `macros`）。
- 依存の `ctutils` を 0.4.5 に上げ、RUSTSEC-2026-0385 を解消しました（#802）。

## v0.2.0-alpha.35 — 2026-10-22（アルファ）

R2b-2（タグのアドレスの不透明化、#781〜#784 と docs・版）。詳細設計は [docs/hub/driver/banto-hub-driver-address-design.md](docs/hub/driver/banto-hub-driver-address-design.md)。**DB の形は変えていません**（マイグレーションはありません。alpha.34 の DB をそのまま開けます）。

### 変更

- **アドレスを正規形で保存する**: タグを保存すると、接続のドライバがアドレスを解析し、正規形を `address` に保存します。Modbus は 6 桁（`40001` → `400001`）、SLMP は大文字・先頭ゼロなし（`d100` → `D100`）。保存後の画面・REST・MCP の応答は正規形です。
- **保存時に全タグを検証する**: 無効のタグ・`string` のタグも、接続のドライバで検証します。データ型との不整合（ビット指定は `bit` だけ、領域とデータ型の不整合、SLMP の 64 bit、Modbus の `string` など）は保存の時点で入力エラーになります。
- **接続のプロトコルの変更・グループの別のドライバの接続への移動**: 配下の全タグを新しいドライバで解析し直します。1 件でも通らなければ、タグ名・アドレス・理由の一覧（最大 5 件と「ほか N 件」）つきで断ります。全部通れば正規形に書き直します。
- **既存の行は書き換えません。** 保存し直すまで綴りのままで、読み出し・収集は綴りのままでも動きます。移行・全件の照合・起動前の確認・自動バックアップはありません（使用者無しの前提、2026-10-22 のオーナー決定）。
- **REST の形の変更**: `POST /api/tags/parse-addresses`（接続 id と最大 10000 件の項目を渡し、正規形・領域・書き込める領域かを返す）を足し、`GET /api/tags/address-writable` を削除しました。MCP の `create_tag` / `update_tag` の説明にも正規形を書きました。
- **CSV の取り込み**: 「既存更新」の差分を、接続ごとにサーバーで解析した正規形で比べます。
- **書き込み可の既定**: 領域が書き込める（判定が確定した）ときだけ既定で ON にします。判定できなかったときは OFF のままです。読み取り専用と確定した領域は ON にできません。
- **`InvalidAddress` は接続を切らない**: アドレスを解釈できないエラーは、ドライバの分類で致命ではなく、そのタグだけのエラー（`ItemError::Unsupported`）になります。
- **書き込みのアドレスの解析に失敗したとき**は 422 を返し、PLC には届かず、監査ログに `failed` の 1 行が残ります。
- **内部**: Hub の計画・即時読み取り・書き込みの `"modbus-tcp"` によるアドレスの解析の分岐を消し、ドライバのレジストリの `parse_address` に置き換えました（broker・`PlcClient` の要求の型は R2b-3 まで `Address` のままで、橋 `Address::from_driver_address` で戻します）。ChronoGazer は旧規則のままです（R2b-7 で追従）。

## v0.2.0-alpha.34 — 2026-10-22（アルファ）

この版のタグは付けません（2026-11-02 オーナー決定。付ける条件だった実機の確かめ C-1〜C-14 が S7 の対象外になったため）。

### 上げる方への注意: 戻せない DB の切り替え（必ず読んでください）

- **この版は DB を戻せない形に作り直します。** banto-tags の DB マイグレーション 0025（`plc_connections` の固定列を `settings`（JSON）へ移し、パスワードを別の表 `plc_connection_secrets` へ退避する）と 0026（平文の清掃を数えるトリガ）が当たります。**一度起動した DB は alpha.33 以前の banto-hub では開けません。** ChronoGazer の DB にも同じマイグレーションが当たります（ChronoGazer の行は `modbus-tcp`・`slmp`・`hub` だけでパスワードは無く、挙動は変わりません）。
- **自動のバックアップ**: 移行の直前に、DB の隣へ `<DB>.before-0025-<UTC の日時>.bak`（例: `banto-hub.sqlite3.before-0025-20261022T031500Z.bak`）を作ります。移行が要らないとき（新規の DB・移行済みの DB）は作りません（ChronoGazer は行の無い DB でも作りません）。**それでも、更新前に自分でも DB をバックアップしてください。**
- **バックアップにはパスワードが入りません。** `.bak` は postgres 接続のパスワードと、未適用キュー（承認待ちの変更）の中のパスワードを取り除き、空きページに残らないよう `VACUUM` してから完成させます（作りかけの `.bak.partial` は平文を含みうるので、次の起動で必ず消します）。**`.bak` に戻したら、postgres 接続のパスワードを入れ直してください。** 動作を確かめたら `.bak` は消してかまいません（自動では消しません）。
- **戻し方**: banto-hub を止める → alpha.33 を入れ直す → DB を `.bak` に差し替える（元の `-wal`・`-shm` は消す）→ 起動 → postgres 接続のパスワードを入れ直す。移行の後に Hub で行った変更（接続・タグ・API キー・監査ログなど）は戻りません。手順の詳細は [運用ガイド](docs/hub/banto-hub-operations.md) の「alpha.34 への更新と、移行・戻し方」。
- **起動前の確認（preflight）**: 移行の前に DB の写しで予行をし、新しい検証を通らない接続や、ドライバの無い接続が 1 件でもあれば、**DB を一切変えずに起動を断ります**。メッセージに行の一覧（接続 id・名前・プロトコル・理由）が出ます。alpha.33 の banto-hub で該当の接続を直すか削除してから、この版で起動し直してください。alpha.32 以前の DB でも同じ確認が走ります。
- 設定パッケージは版 2 のままです（読み書きの形は変えていません）。パスワードは持ち運べないので、取り込んだ後に postgres 接続で入れ直します。

### パスワードの保管

- **Windows**: postgres 接続のパスワードを DPAPI（マシンスコープ）で封印して DB の `plc_connection_secrets` に置きます。サービス・デスクトップ・昇格ヘルパーのどれからでも開けます。**DB を別の PC に移す・OS を入れ直すと開けなくなります。** その接続は `passwordState: "unreadable"`（`none` / `set` / `unreadable`）になり、接続のドロワーに「パスワード: 読めません（この PC で再入力してください）」と出ます。**空のパスワードで繋ぎに行くことはありません**（`trust` 認証の DB でも繋がない）。接続を編集してパスワードを入れ直すと直ります。
- **Windows 以外**: 今までどおり平文（`plain-v1`）で置きます。起動ログと状態の画面に「秘密値を平文で保存しています（Windows 以外）」の警告を出します。非 Windows の DB を Windows の Hub で開くと、起動時に DPAPI に封印し直します。
- 未適用キューのペイロードのパスワードも、積む時点で封印します。適用済み・取り消した行（履歴）にはパスワードも封印した値も残しません。
- 平文を取り除いた後は、起動時に `VACUUM` と WAL の切り詰めで空きページと WAL からも消します（途中で落ちても「清掃待ち」の印が残り、次の起動でやり直します）。DPAPI の失敗は起動を止めず、状態の画面（管理者向け `GET /api/status` の `secretStorage`）に「移行待ちの秘密値が平文で残っています（n 件）」と出します。
- DB Sink サイドカー・DB ブリッジの設定（`GET /api/sink/config`・`GET /api/ingest/bridge-config`）は、読めない接続を載せず `unavailableConnections` / `unavailableSources` に理由付きで出します（`password: null` で返すことはしません）。古いサイドカーはその接続に繋ぎません。

### 変更

- **REST・MCP の形**は変えていません。足したのは接続の応答の `passwordState` と、状態・サイドカー設定の上の欄だけです。
- **MCP の接続ツール**（`create_connection` / `update_connection`）が `push` と `settings` を扱えるようにした（#768。取り込み口 `push` の `stale_timeout_ms` と DB ブリッジの設定）。
- **PostgreSQL 接続にサーバー側の `statement_timeout`（30 秒）を課した**（#769。Hub 内の Source と DB ブリッジの両方）。クライアントが future を捨てた後も DB 側で走り続ける文に上限を付けます。**PgBouncer などのプーラー経由では、`ignore_startup_parameters = options` を設定しないと接続を断られます。その設定で通しても `options` が捨てられるのでサーバー側の上限は掛かりません**（プーラー経由では `SHOW statement_timeout` で確かめてください）。
- **内部**: 接続の検証をドライバのレジストリから引くようにした（`push`・`postgres`・`virtual` は `DriverKind::HostProvided` として登録）。接続の設定は `settings` の JSON に保存します。`ALLOWED_PROTOCOLS` は ChronoGazer と旧い平らな検証のための旧規則として残します（R2b-7 まで）。
- **修正（テスト）**: ingest の送り手のタイムアウトのテストのフレークを直した（#770）。

## v0.2.0-alpha.33 — 2026-10-21（アルファ）

### 上げる方への注意: DB のバックアップ

- **更新前に DB をバックアップしてください。** DB マイグレーション 0023・0024（`plc_connections` の作り直し・`settings` 列の追加・push のキーを接続内で一意にするトリガ）を足したため、**旧版の banto-hub では新しい DB を開けない可能性があります**（アルファのため戻す手順は用意していません。戻すときはバックアップの DB に差し替えます）。
- 設定パッケージは版 2 のままです（足すだけ）。push 接続の `settings`（DB ブリッジは `dbConnectionName`）を含みます。取り込み口の API キーは設定パッケージには入らず、取り込み後に発行し直します。

### 変更

- **取り込み口 `push` を足した**: 外部の送り手（スクリプト・ゲートウェイ・DB ブリッジなど）が値を Hub へ送り込める接続の種類 `push` です。送るための API キーのスコープ `ingest:#{接続 id}` を足しました（`read` / `write` / `admin` とは別で、`admin` でも送れません）。
  - 送り口は REST `POST /api/v1/ingest/{id}/values` と WebSocket `GET /api/v1/ingest/{id}/stream` です。
  - 上限は、1 メッセージ 1,000 件、WebSocket 1 メッセージ 256 KiB、REST の本文 1 MiB、接続ごとに 20 メッセージ/秒・5,000 件/秒です。超えたメッセージは全体を断ります。
  - 認証の失敗や上限の超過は監査に残します（照合できたキーの拒否・上限の超過の端は間引き、値は載せません）。
  - 接続のフォームとドロワーに push の設定（受信のタイムアウト・ブリッジ）と送り手向けの URL・受信の状態を足し、状態の画面に「送り手待ち」「受信中」を出します。
  - DB ブリッジが読む `postgres` 接続は、ブリッジが参照している間は削除を断ります。
- **DB ブリッジを足した（banto-hub-sink）**: banto-hub-sink が PostgreSQL を読み、push で Hub へ送ります。ブリッジの設定は Hub の `GET /api/ingest/bridge-config` から取ります（ブリッジのキーに `ingest:#{id}` が必要）。値の変換と品質の判定は Hub 内の DB Source と同じで、同じ SQL を読めば落ち着いた後の値・品質が一致します。
- **共有 crate `banto-db-source` を足した**: Hub の DB Source の変換・列の対応・品質の判定を移し、Hub とブリッジで共有します（Hub の挙動は変えません）。
- **修正**: 接続のドロワーで受信の状態の取得が重なって古い結果で上書きされうるのを直列にし、閉じるときに打ち切るようにしました。DB ブリッジの停止が上限を超えてもタスクを手放さず、source ごとに問い合わせを 1 本に限るようにしました。

## v0.2.0-alpha.32 — 2026-10-20（アルファ）

### 上げる方への注意: DB のバックアップと、設定パッケージの書き出し直し

- **更新前に DB をバックアップしてください。** DB マイグレーション 0022 を足したため、**旧版の banto-hub では新しい DB を開けない可能性があります**（アルファのため戻す手順は用意していません。戻すときはバックアップの DB に差し替えます）。
- **alpha.31 以前で書き出した設定パッケージは読み込めません。書き出し直しが必要です。** 設定パッケージを版 2 にしました（下記）。旧版との互換性は持たせません（オーナー決定 2026-10-19）。

### 変更

- **収集グループ名を接続ごとに一意にした（DB マイグレーション 0022）**: これまでグループ名は全体で一意でしたが、別の接続なら同じグループ名を使えるようにしました（同じ接続の中では引き続き重複できません）。
- **設定パッケージを版 2 にした**: グループとタグを接続名との組で参照します。版 2 のパッケージでは、版 1 で省略できた項目（ワード順・CPU 種別・シンクのグループなど）も必須です。欠けているパッケージは、項目の場所を示すエラーで読み込みを断ります。
- **修正（SLMP。slmp v0.2.1、#717）**: 応答が TCP で分割して届いたときに、不要な切断・再接続をしていたのを直しました。

## v0.2.0-alpha.31 — 2026-10-20（アルファ）

- **挙動の変更（banto-hub のシェルと `/status`。#661 661-5、2026-10-20）: シェルが profile の形を見てから Desktop を許し、終了コード 4・5 の窓と設定モードへの戻しを出す**（docs/hub/banto-hub-t17-design.md の「#661 661-5 実装メモ」）。起動・再試行・切り替えの後・[設定モードに戻す] の後に、このアプリで Hub を起動する前に profile の DACL を読むだけで見て、運用モードの形（締まっている）なら起動せず「運用モード（停止中）です」／「運用モードのまま残っています」（終了コード 5）の窓を出す（照会に失敗したときも同じ）。トレイと `/status` に [設定モードに戻す]（サービスを `relax-only` で開始し、戻らなければ `banto-hub-elev.exe grant-profile-acl` を UAC で起動）を足した（invoke `restore_setting_mode`）。運用モードへの切り替えが 4 で止まれば「運用モードにできませんでした」。サービスに接続している間は 5 秒ごとに SCM を見張り、止まったら終了コードと形で窓を選ぶ（止まる途中の後も選び直す）。`/status` に「切り替えの間は収集が止まります。」と段ごとの進み具合を出し、invoke のエラーは `[object Object]` にせず文にする。`logs\banto-hub-desktop-YYYY-MM-DD.log` を新設し、設定モードへの切り替えの開始・完了と終了コード 5 の案内を起きた時刻で書く。実機確認は未。 Service の画面でサービスが止まったら窓を Fallback の画面へ移し、Running に戻ったら Service の画面へ戻す。
- **挙動の変更（banto-hub の昇格ヘルパー `banto-hub-elev`。#661 661-3、2026-10-20）: `grant-profile-acl` を下から緩める書き方にし、戻す相手の記録を書くようにし、`reset-password`・`revert-to-commissioning` は profile が使用中なら断るようにした**（docs/hub/banto-hub-t17-design.md の「#661 661-3 実装メモ」）。`grant-profile-acl`（と `service-install` の最後の手順）は profile の木を上から書き直す（`reset_acl`）のをやめ、サービスの「設定モードへ」と同じ `relax_tree`（下から順に、profile 自身を最後）で書く。書く前に、緩める組（指定の利用者 + DACL から引き継ぐ利用者）を HKLM `SYSTEM\CurrentControlSet\Services\BantoHub\Parameters\Profiles\<id>\Owners` に書く（書けなければ ACL を変えずに断る。サービスが登録されていなければ書かずに 1 行知らせて続ける）。profile が運用モードの形のまま残っていれば修復として扱い、記録の組 + 指定の利用者で緩める。記録が無い・使えなければ、指定の利用者と今の DACL で「読み取りと実行」を持つ利用者（締めたときの組）で緩め、警告する。`reset-password`・`revert-to-commissioning` は DB を開く前に profile の mutex（`Global\BantoHub.<id>`、Hub と同じ）を取り、取れなければ何も開かずに「使用中です」で失敗（終了コード 1）する。出力の文言（書いた数・飛ばした物の行）が変わった。
- **banto-hub の core: 設定モード ⇔ 運用モードの切り替えの待ちと判定を ChronoGazer と同じにした（#661 661-4、画面への配線は 661-5）**: (1) 待ちの部品（`PendingWatch`・`SwitchTimings`・`ServiceExit`（共有 crate では `ServiceEnd`）・`RelaxOnlyOutcome`・`relax_only_and_wait`・`SwitchClock`）を ChronoGazer の `mode_switch` から共有 crate `banto-service-control` の `switch_wait` へ移した（ChronoGazer の挙動と呼び元の名前は変えない）。(2) `HostSwitchEngine` は、サービスを開始・停止する間（START_PENDING／STOP_PENDING）、checkpoint が進む限り段の期限を延ばし（`PendingWatch`。止まったまま段の待ち時間を過ぎたら失敗、全体の上限 30 分で止める。`set_overall_limit` で変えられる）。(3) 開始の後に Running を経ずに Stopped になったら終了コードで分け、4 は `ServiceFault::CannotOperate`、5 は `ServiceFault::LeftTight` を `HostSwitchState::service_fault` に載せて `Faulted` にする（停止の結果が 5 のときも、デスクトップへ渡さず `Offline` で失敗にする）。(4) STOP が 1061／1052 で断られたら失敗にせず「切り替え中」として `ServiceStopping` で待ち、Stopped なら結果を取り、Running に戻ったら STOP を出し直す（3 回まで）。(5) 緩めるだけの開始 `host_switch::relax_only_and_wait`（`relax-only`、Stopped のときだけ。0 = 緩めた、5 = 締めたまま）を足した。`HostSwitchState` に `service_fault` を足した（構造体の直接構築は無い）。
- **挙動の変更（banto-hub の Windows サービス。#661 661-2、2026-10-19）: サービスが使う profile（`BANTO_HUB_PROFILE`）の木を運用モードの形に締めてから Hub を動かし、SCM の STOP で設定モードの形に緩める**（2026-10-19 オーナー決定。docs/hub/banto-hub-t17-design.md の「#661 661-2 実装メモ」）。開始すると profile を辿らずに確かめ、リンク・ハードリンク・EFS・開けないファイルがあれば何も変えずに終了コード 4。通れば「SYSTEM・Administrators はフル、利用者は読み取りと実行、所有者 Administrators」に締め、`config`・`data`・`logs`・`data\audit-spool`（監査の保留も必須になった）に印を置いてから収集を始める。緩めるときに「変更」を戻す相手は、設定モードの形から締めるときだけ profile の DACL から採り、締める直前に HKLM `SYSTEM\CurrentControlSet\Services\BantoHub\Parameters\Profiles\<id>\Owners`（REG_MULTI_SZ）に記録する（0 人なら何も変えずに 4）。締めた形からの再開は記録を使い、上書きしない（記録が使えなければ何も変えずに 5）。STOP は Hub を止めて設定 DB を閉じ、tokio ランタイムを終えてから（どちらかが欠ければ緩めずに 5）、最後の行を書いてサービスログを閉じ、緩める。PRESHUTDOWN では緩めない。開始の引数 `relax-only` で、Hub を動かさずに記録の相手で緩めるだけの開始を受ける（知らない引数は何も変えずに 3）。サービスログはサービスの開始の直後ではなく、profile を握って排他を取った後に開く（それより前の失敗は終了コードだけ）。STOP の後の「Windows サービスを停止しました」の行は出なくなった。終了コードの定数を `banto_hub_core::service_manager::HUB_EXIT_*` に移した。**既知の制限**: `BANTO_DB`・`BANTO_HUB_DATA` が profile の外ならサービスログに 1 行出すだけで締めない（#659 と合わせて決める）。画面（終了コード 4・5 の窓）と昇格ヘルパーの記録の書き直しは 661-3〜661-5。実機確認は未。
- banto-hub の core: profile のフォルダ（`config`・`data`・`logs`・`data\audit-spool`）を共有 crate `banto-safe-root` で開いて握り、ハンドルの組（`ProfileDirs`）で受け取れる形にした（#661 661-1。**挙動は変えない**: デスクトップ・コンソールは `Mode::Plain` で、作る物は以前の `create_dir_all` と同じ）。`HubRuntime::start_with_profile_dirs`・`try_acquire_profile_lock_in`・`RunningHub::shutdown_and_report`（停止の最後に設定 DB を閉じる。`shutdown` も閉じる）・`hub_log::enable_service_log_file_in`・`profile_paths::is_outside_profile`／`external_path_line` を足し、書き込み受付の状態ファイルは `ManagedDir::write_atomic` で書く（一時ファイルの名前が `.<名前>.tmp-<nonce>` に変わった）。サービスが締めてから動く形への切り替えは 661-2。
- **修正（ChronoGazer のシェル。#687、#623 の実機確認 2026-10-19）**: 運用モードで動いている間にサービスが終了コード 4・5 で止まったとき、最初に一般の「サービスが止まりました」の窓が出ていたのを、最初から終了コードに合った窓（5 →「運用モードのまま残っています」[設定モードに戻す]・[運用を再開]、4 →「運用モードにできませんでした」、運用モードの形のまま停止 →「運用モード（停止中）です」）にした。判定は起動のときと同じ表。
- **修正（共有 crate `banto-safe-root`。#623 S-1、2026-10-19）: 運用モードへ締めている最中に、締める前から握っていた古い `DELETE` のハンドルでフォルダを木の外へ移されると、移った先に書いたまま締め終えていた**（実機確認で発見）。書く歩き方（締める・緩める・修復）は、ルート以外のフォルダの部分木を書き終えた後に本当のパスが木の中かをもう一度確かめ、外なら新しい `TreeProblem::MovedOut` で扱う（締めるは止めて緩め直す、緩める（`relax_tree`、下から）は記録して続け、そのフォルダ自身には書かない。修復（`reset_acl`、上から）は記録して続けるが、気づいた時点でそのフォルダ自身は既に書かれて移った先にある）。移される前に書いた分は移った先に残る（既知の制限）。`ResetSkips` に `moved_out` を足し、banto-hub-elev・chronogazer-elev は飛ばした物として警告に出す（網羅の `match` は腕を足す必要がある。workspace の中だけ）。
- **修正（ChronoGazer の設定画面。#623 の実機確認、2026-10-19）**: 「運用モードに切り替える」が断られたとき、赤字に `[object Object]` と出ていた。Tauri の invoke は Rust の `BantoError` を `{ kind, message }` のオブジェクトで返すのに、画面が文字列にそのまま変換していた。`errorText()` で `message`（検証エラーは `field_errors` の文）を取り出し、取り出せない形でも一般の文言を出す。設定画面の共通の `errorMessage()` とグループ画面にも同じ受け取りを入れた。
- **修正（ChronoGazer のシェル・`banto-service-control`。#623 実機確認、2026-10-19）: 締めている間（START_PENDING）の STOP が 1061 でなく 1052（`ERROR_INVALID_SERVICE_CONTROL`）で断られても、トレイの「設定モードへ」が権限の失敗と表示せず、Running を待って出し直すようにした。** `ServiceManagerError` に `InvalidControl`（1052）を足した（網羅の `match` は腕を足す必要がある。workspace の中は banto-hub の `describe_service_error` だけ）。1052 は START_PENDING／STOP_PENDING のときは待って出し直し、直後の照会が Stopped ならその結果を取り、Running なら STOP を 1 回だけ出し直す（それでも 1052 なら失敗）。
- **挙動の変更（ChronoGazer のシェル。#623 PR-4、2026-10-19）: 設定モード ⇔ 運用モードを画面から切り替えられるようにした**（設計は docs/chronogazer/chronogazer-service-design.md §4 の「#623 PR-4 の実装メモ」）。
  - **設定画面の「運用モード」**（新設、この PC の中で記録している窓の admin だけ）: 「このPCで常時記録する（運用モード）」へ切り替える。「Windows の起動時に自動で開始する（推奨）」は既定でチェックし、管理者の許可（UAC）を 1 回求めて自動開始にする。切り替えるとこの PC の中の記録エンジンを止め（最終 flush）、新しい画面が常時記録の仕組み（サービス）を開始して、ファイルの権限を設定する間の段階を出す。**切り替えの間は収集が止まります**（画面にも出す）。
  - **トレイの「設定モードに切り替える」**（サービスの画面のとき）: サービスを止め、ファイルの権限を戻し終わるのを待って、この PC の中で記録を始める。権限の設定の途中なら終わるのを待ってから止める。
  - **接続できない状態の窓**: データのフォルダが運用モードの形のまま止まっていたら「運用モード（停止中）です」と [運用を再開]・[設定モードに切り替える]、権限を戻せずに止まった（終了コード 5）なら「運用モードのまま残っています」と [設定モードに戻す]（まず UAC なしで戻し、戻らなければ UAC で直す）、運用モードにできなかった（終了コード 4）なら「運用モードにできませんでした（理由はログ）」と [設定モードで続ける]。
  - **デスクトップのログ**: 設定モードの間、`logs\chronogazer-desktop-YYYY-MM-DD.log` に切り替えの開始と完了を書く（運用モードの間に起きた分は、設定モードに戻ってから起きた時刻で書く）。古いファイルはサービスのログと同じ保持日数で消える。
  - 共有 crate `banto-service-control` の `ServiceManagerError` に `AlreadyRunning`（1056）・`CannotAcceptControl`（1061）を足した（網羅の `match` は腕を足す必要がある。workspace の中は banto-hub の `describe_service_error` だけ）。
  - **既知の制限**: 切り替えの途中でトレイの「終了」を押すと、60 秒まで待ってから終わる。外部の `data.dir`（#659）の一言は切り替えの画面に出していない。実機確認は未。
- **挙動の変更（ChronoGazer の Windows サービスと昇格ヘルパー。#623 PR-3、2026-10-18）: 設定モード ⇔ 運用モードの切り替えで、サービス自身がデータのフォルダ（`%ProgramData%\ChronoGazer` の下すべて）の ACL を付け替える**（2026-10-18 オーナー決定。docs/chronogazer/chronogazer-service-design.md §5 と §4 の「#623 PR-3 の実装メモ」）。
  - **サービスの開始（運用モードへ）**: データに書く前に、フォルダの木の全体を辿らずに確かめ、**リンク（ジャンクション・シンボリックリンク・reparse point 全般）・ハードリンク・EFS・開けないファイルがあれば何も変えずに起動を断る**（新しい終了コード 4。理由の一覧は日次ログ）。通れば「SYSTEM・Administrators はフル、インストール利用者は読み取りと実行、所有者 Administrators」に締め、すべてのフォルダに利用者が消せない印のファイル `.banto-safe-root` を置いてから、収集を始める。締めている間（START_PENDING）は SCM が停止を断る（1061）。インストール利用者の記録（`InstallUserSid`）が無いときは、以前の「SYSTEM・Administrators だけで続ける」ではなく、**何も変えずに終了コード 4 で止まる**（運用モードには登録が要る）。開始の引数に知らない語が来たときも何も変えずに終了コード 3。
  - **サービスの停止（SCM の STOP = 設定モードへ）**: 進行中のバックアップ（作成・復元の適用）が終わるのを待ち（打ち切らない。新しい受け付けは 503）、エンジンを止めて DB を閉じ、日次ログに「ACL を緩め始めます」と書いて**ログを閉じてから**、利用者の「変更」に戻して終わる。緩めた後は日次ログに書かない（以前の「Windows サービスを停止しました」の行は STOP では出ない）。緩められなければ終了コード 5。**エンジンの後始末が予算内に終わらなかった（時間切れ）ときも緩めずに締めたまま終了コード 5**（DB や待ち受けが閉じ切っていない可能性があるため。`relax-only` で戻す）。**緩める前にエンジンの非同期ランタイムそのものを終わらせる（最大 10 秒。終わらせられなければ緩めずに締めたまま終了コード 5）**。停止の前から開いたままの要求は待ち受けの停止では止まらず、緩めた後に本文が届くと閉じた DB へ当たって監査の退避ファイルを利用者のフォルダへ書きうるため。ランタイムを終わらせれば、そうした要求も含めて残りの処理は全部止まる（2026-10-19 オーナーレビュー）。**緩める前に、古いログの削除（`logs\` の保持期間の掃除）の終わりも待つ（最大 10 秒。終わらなければ緩めずに締めたまま終了コード 5）**（2026-10-19、#623 PR-3 の後追い。緩めた後にサービスがフォルダの中を開かないため）。起動時の削除だけでなく、日付をまたいで動いたときに日次ログの切り替えで始まる削除も含めて全部を待ち、停止の最後の行が日付の切り替えを起こしても新しい削除は始めない（PR #684 のレビュー）。サービスの A1 の排他の範囲は「握ったルートの本当のパス + DB の名前」で DB の末端のリンクは解かない（デスクトップと範囲がずれない）。**OS のシャットダウン（PRESHUTDOWN）と異常終了では締めたまま**（運用モードは再起動をまたいで続く）。運用中にフォルダの権限が外から変えられたら（管理者の `icacls`・グループポリシー・古いハンドル）、エンジンを止めて締めたまま終了コード 5。
  - **`sc start ChronoGazer relax-only`**: 締めたまま止まったサービスを、エンジンを動かさず（Running を報告せず）に設定モードへ戻す開始。Operators なら UAC なし。
  - **昇格ヘルパー `chronogazer-elev grant-data-acl`・`service-install`**: 書く前に A1（サービスかデスクトップの記録エンジンが動いているか）を確かめ、**動いていれば何も書かずに 1**。書くのは設定モードの形への戻し 1 回（下から順にルートを最後。印のファイルはそのまま）。`secrets\`・`hub-keys\` だけを別に書き直すことはしなくなった。
  - **デスクトップ**: 起動時にデータのルートの DACL を読み、**運用モードの形のまま（サービスが落ちた・OS の終了で止まった）なら、プロセスの中の記録エンジンを起動しない**（接続できない状態の画面。文言・[運用を再開]・[設定モードに切り替える] のボタンは次の PR）。設定モードの形・以前の形（継承の DACL）は今までどおり起動する。
  - **既知の制限**: 一度でも運用モードにしたフォルダでは、設定モードの利用者はフォルダをフォルダごと消せない（印のファイル。中身は消せる。`uninstall` も印は消さない）。締める前から利用者が開いていたハンドルは締めた後も効く（印・確かめ直し・見張りで狭める）。`data.dir` を外部に向けているときはその先は対象外（#659）。緩めるときに飛ばした名前はサービスのログに残らない（終了コードだけ）。詳細は docs/chronogazer/chronogazer-service-design.md の「#623 PR-3 の実装メモ」。
  - 共有 crate に足した口: `SafeRoot::open_managed` は作るときの記述子を呼ぶたびに渡す形に変わった（破壊的。呼び手は workspace の中だけ）。`ManagedSet::take`・`PinnedDir::watch_security`（`SecurityWatch`）・`banto_instance_lock::try_acquire_in`・`FileSecretStore::open_in`・`ServiceContext::report_stop_progress`（STOP_PENDING の checkpoint を処理の進みで進める）。
- 共有 crate `banto-safe-root` に、利用者が触れるかもしれない木の中をサービス（LocalSystem）が**リンクを辿らずに**扱う部品を足した（#623 PR-1b。アプリへの適用は後の PR）。ルートと管理するフォルダを辿らずに開いて握り（本当のパス・所有者・既知のフォルダを確かめる）、その中の名前 1 要素を握ったハンドル基準で作る・追記する・読む・原子的に置き換える（宛先がフォルダ・ジャンクションなら断る）・消す（開いた後の属性で、リンク・フォルダは消さない）・列挙する。SQLite などへ渡すパスは、本体と付随の名前がリンク・ハードリンクでないことを確かめてから作る。プロセスの Redirection Guard を有効にする関数も足した（配線は後の PR）。あわせて、昇格ヘルパーが中の子をファイル ID で開いて書き直すとき（`grant-data-acl`・`grant-profile-acl`）に、列挙の後に木の外へ移された物へは書かないようにした（開いた後に本当のパスが木の中かを確かめる）。`banto-instance-lock` の診断ファイルの確かめはこの crate の部品に寄せた（挙動は同じ）。
- 共有 crate `banto-safe-root` に、設定モード ⇔ 運用モードの切り替えでサービス（LocalSystem）自身がルート／profile の木の全体の ACL を**締める・緩める**部品を足した（#623 PR-1c。アプリへの適用は後の PR）。`DirAccess` に利用者の権利（「変更」= 設定モード／「読み取りと実行」= 運用モード）と `ModeAccess`（2 つの形の対。利用者が 0 人なら作れない）を足し、`check_dacl` は「読み取り」の利用者が所有者の形を許さなくなった。1 周目（`scan_tree`）は木の全体を辿らずに確かめ、reparse point（tag を問わず）・ハードリンク・EFS・開けない子・深すぎる木があれば**何も変えずに**断る。2 周目（`close_tree`）は上から順に締めてから中を列挙し、途中で想定外の物に会えばその場で止める（呼ぶ側が `relax_tree` で緩め直す）。緩める（`relax_tree`）は下から順にルートを最後に書き、飛ばした物は締まったまま残す。どれも ID で開いた物の本当のパスが木の中であることを確かめてから書き、所有者を Administrators に移す。管理するフォルダに利用者が消せない印のファイル `.banto-safe-root` を置く `ensure_marker`（印は綴りでなく OS の名前の解決とファイル ID で見分ける）（置いた直後に握ったハンドルで reparse 属性を読み直す）、パスで渡す直前の確かめ直し `recheck`／`reopen_path_checked`、デスクトップがルートの DACL を読むだけでモードを見分ける `classify_mode`／`observe_root`（Desktop を断るのは運用モードの形のときだけ）も足した。2 周目はフォルダに書いた直後・列挙の前に**すべてのフォルダ**へ印を置く（締めた直後に、締める前から開いていた書き込みのハンドルで空のフォルダをジャンクションにされる筋を、空のフォルダを残さないことで塞ぐ。置けなければ止める）。一度でも運用モードにした木では設定モードの利用者がフォルダをフォルダごと消せなくなる（中身は消せる）。昇格ヘルパーの `reset_acl` は同じ歩き方の部品に乗せ替えた（挙動は同じ。印のファイルだけは印の記述子のまま）。`Mode::Plain` の `final_path` は `\\?\` を外した形に揃えた。
- **破壊的変更: banto-hub-sink の設定ファイル（Hub の API キー入り）の置き場を `%ProgramData%\BantoHub\sink\banto-hub-sink.toml` だけにした（#630、2026-10-17 オーナー決定）**。以前の置き場（`%ProgramData%\BantoHub\` の直下・exe の隣）は一般の利用者（`Users`）が読め、ルート直下には一般の利用者が先に同じ名前のファイルを作れた。
  - 置き場 `sink\` は SYSTEM・Administrators だけ・所有者 Administrators の保護された ACL。新しい固定のアクション `banto-hub-elev.exe prepare-sink-config` が確かめ終えてから作る・整える（一般の利用者が先に作った `sink\` は何も変えずに断る）。中の設定ファイルの所有者と ACL も整え直し（中身は読まない）、`banto-hub-sink.toml.example` はインストールのたびに差し替える。インストーラは NSIS で `.example` を置く代わりにこれを呼ぶ。
  - サイドカーは**置き場とファイルが保護されていなければ起動しない**（理由を 1 行ずつ出し、`prepare-sink-config` を案内する）。**旧い置き場は読まない。旧い置き場に `banto-hub-sink.toml` があれば、案内を出して起動しない**（旧いファイルを自動で消したり動かしたりはしない）。LocalSystem のサービスは環境変数 `BANTO_HUB_SINK_CONFIG` を見ない（コンソールの `run` だけが見て、指したファイルにも同じ確かめをかける）。
  - **移し方**: 上書きインストール（または `prepare-sink-config`）の後、管理者のメモ帳で `sink\` の中の `.example` をコピーして `banto-hub-sink.toml` を作り、旧いファイルの内容を写す（移動しない）→ 旧いキーは他の利用者が読めた可能性があるので、Hub で新しいキーを発行して書き、古いキーを失効する → `prepare-sink-config` → 旧いファイルを消す → `BantoHubSink` を開始。設定ファイルを編集するたびに `prepare-sink-config` を実行する（メモ帳で保存すると所有者が編集した管理者になり、そのままでは起動しない）。手順は docs/hub/banto-hub-operations.md §12。Hub が止まっている間のループバックのポートの先取りは #644。
- banto-hub-sink の外部 DB のユーザーには `INSERT` に加えて `SELECT` が要ることを docs に明記した（起動時と 30 秒ごとの保存先の検査 `SELECT ... LIMIT 0` に使う。#616）。Hub のサービスログで、シミュレーションモードの注意が設定の 1 回の変更で 2〜4 回出ていたのを、同じ文面は続けて出さないようにした（起動時・再び有効にしたとき・文面が変わったとき・10 分以上経った後は出す。#616）。
- Hub の OPC UA 読み取り専用サーバーを追加。既定は無効・loopback 待受で、管理画面から明示的に有効化できる。SecurityPolicy None / Anonymous のため LAN 公開は明示設定が必要。Hub の実タグだけを公開し、タグ追加・削除・改名・型変更、品質と採取/品質遷移時刻を同期する。文字列タグと試験用サンプルタグは公開しない（#201）。
- banto-hub のシェル・トレイの health 判定で、`profile.lock` が「アクセス拒否で開けない」ときを「無い・壊れている」と分けた（#626 PR-C）。ワイヤ上の profile-id が一致していれば Healthy として扱い、所有者以外の利用者（Operators だけの利用者・UAC の分割トークンの管理者）でも、profile ディレクトリを保護したあとにサービスの画面へ繋がる。無い・壊れている・ディレクトリなど通常のファイルでない・その他の読み取り失敗は従来どおり「所有者不明」（拒否は、ファイルが在る確かな証拠ではなく、このトークンでは開けないことだけを示す）。`banto-instance-lock` に区別つきの `read_owner_info_detailed` を足した。
- **banto-hub-elev の `grant-profile-acl` を昇格の境界として作り直した（#626 PR-B、2026-10-16 オーナー決定）**。以前は、昇格したプロセスが呼び出し元の環境変数（`BANTO_HUB_ROOT`・`ProgramData`）でルートを決め、パスで（自動の伝播つきで）書いていたため、profile の owner が昇格した ACL の書き込みを途中・末尾のジャンクションやハードリンクの先、`C:` のような profile-id で任意の場所へ向けられた。**挙動の変化**:
  - **profile の DACL は保護された形に変わる（親から継承しない）**: SYSTEM・Administrators のフルコントロール、owner ごとに「変更」、**所有者は Administrators**。中のフォルダ・ファイルも同じ形に書き直す。**継承を切る**ので、`%ProgramData%` から継承していた `Users` の読み取りは無くなり（owner でない利用者は profile を読めない）、親に足した ACE・profile に手で足したグループなどの ACE も流れない・消える。上書きインストール（`service-install`）のたびに既存の profile もこの形に書き直す。
  - 既存の owner は引き継ぐ（明示の「変更」以上を持つ利用者。足していく意味は今と同じ）。フルコントロールは「変更」に狭める。引き継がない ACE は 1 行ずつ出し、拒否の ACE を落とすとき・利用者か確かめられないときは警告。
  - 利用者は**この PC の利用者のアカウントだけ**（名前か SID）。`Users`・`Everyone`・`SYSTEM`・グループ・無い名前は断る。省略時は UAC を通した利用者（トークンの利用者の SID）。over-the-shoulder の UAC ではその管理者になる（既知の制限）。
  - ルートは**マシンの環境変数** `BANTO_HUB_ROOT`（展開しない）か `%ProgramData%\BantoHub` だけ。このプロセス・利用者の環境変数は見ない。`%…%` を含む値・相対パス・ドライブのルート・ネットワークの場所・OS とプログラムの置き場は断る。
  - profile-id は英数字・`_`・`-` の 64 文字まで（先頭は英数字、予約名を除く）。`reset-password`・`revert-to-commissioning` もこのルートと profile-id の決まりに揃えた。全体の profile-id（`BANTO_HUB_PROFILE` など）も `:`・予約名・末尾の `.` と空白を断る（不正なら従来どおり `default` に戻す）。
  - **確かめ終わるまで何もしない**: 不正な利用者・ルート・profile-id では、ACL を変えないだけでなくフォルダも作らない。`service-install` は確かめが通らなければサービスも登録しない。profile が使用中（サービス・アプリが開いている）なら断る（先に止める）。
  - profile の中のジャンクション・シンボリックリンク・ハードリンク・開けない子は辿らず書かず、警告の行を出す。ルート・`profiles\`・profile そのもの・途中のフォルダがジャンクションなら断る。所有者が SYSTEM・Administrators・指定の利用者・実行した管理者のどれでもなければ断る。ルートと `profiles\` の ACL は変えない。失敗は従来どおり終了コード 1。
  - **インストーラの `service-install` では、profile が使用中（シェルがトレイに残っているなど）のときだけ、ACL の付け直しを飛ばして終了コード 0 で終わる**（サービスの登録・Operators・サービス ACL は済む。警告はインストーラには表示されないので、止めてから `grant-profile-acl` を手で実行する）。手で実行する `grant-profile-acl` は使用中なら断る。
  - 拒否の ACE を持つ利用者は引き継がない（拒否が消えて権利が広がるため。警告の行）。ルート・`profiles\` の所有者で断ったときは、所有者を Administrators に取り直す手順を案内する。SID の引数は `S-1-` を大文字で書く。
  - 無いルート・`profiles\`・profile は、確かめ済みの 1 つ上のフォルダを開いたまま、その中に相対で作る（パスで作り直さない）。ルートの親は既にあることが必要で、無い・途中がジャンクションなどで確かめが通らないときは何も作らずに断る（親から順に作ることはしない）。
  - 書き直しの間は profile の排他（mutex）を取って持つ（その間に Hub を起動すると Hub が「使用中」で失敗する）。
  - profile の今の DACL に種類の分からない ACE・SID を読めない ACE があると、書き直さずに断る。条件付き・オブジェクトの拒否も拒否として数え、条件付き・オブジェクトの許可は引き継がない。
  - `reset-password`・`revert-to-commissioning` は、DB を開く前に `profiles\`・profile・`config\` と DB のファイルを辿らずに開いて確かめ、ジャンクション・シンボリックリンク・ハードリンク・本当の場所の食い違いなら DB を開かずに断る。
  - `BANTO_DB`・`BANTO_HUB_DATA` で profile の外に置いた DB・データは対象外。詳細と既知の制限は docs/hub/banto-hub-operations.md §11「profile ディレクトリの権限（ACL）」。
- banto-hub-elev の小さな直し（#642。#641 のレビューと実機確認の Nit）:
  - 断ったときの最後の行の接頭辞が二重（`banto-hub-elev: banto-hub-elev: …`）だったのを 1 回にした（`grant-profile-acl` に限らず、ほかのアクションの失敗の行も）。
  - profile-id の予約名に `COM0`・`LPT0` を足した（elev の許可リストと、全体の profile-id の確かめの両方。`BANTO_HUB_PROFILE=com0` などは警告を出して `default` を使う）。
  - `grant-profile-acl` で、作ろうとしたら既にあったフォルダ（確かめてから作るまでの間に誰かが作った）は、パスではなく確かめ済みの親のフォルダから相対で開き直す。相対で作る・開く名前は、末尾の `.` と空白・`* ? < > | "`・予約名も断る。
- **セキュリティ: 排他の診断ファイル（ChronoGazer の `chronogazer.sqlite3.instance.lock`、banto-hub の `profiles\<id>\profile.lock`）を、リンクを辿らずに書く・読むようにした（#623 PR-2）**。以前は排他を取った後に、パスのまま切り詰めて開いていた。ルートや profile に「変更」を持つ利用者がそのパスを外のファイルへのシンボリックリンク・ハードリンクにしておく、または途中をジャンクションにしておくと、サービス（LocalSystem）が外のファイルを 0 バイトに切り詰めて書けた。今は辿らずに開き、開いたハンドルで「リンクでない・通常のファイル・ハードリンクの別名が無い・本当の場所が渡されたパスと同じ」を確かめてから書く。合わなければ書かずに、理由を各アプリのログに警告として 1 行出し（banto-hub は `[WARN] 排他の診断ファイル: …` をログ・サービスのログファイルへ、ChronoGazer は同じ書式を標準エラー = サービスのログファイルへ。排他は mutex なので起動は止めない。確かめに合わず新しく作ったファイルを消せなかったときも同じ行に出す）、読みは「壊れている」扱い。管理者が決めるルート（banto-hub は `BANTO_HUB_ROOT` か `%ProgramData%\BantoHub`、ChronoGazer は DB の親 = データのルート）だけは本当のパスに直してから組み立てるので、ルートがジャンクション・マウントポイント・シンボリックリンク・`subst` を通る構成でも、これまでどおり書かれ、banto-hub の health も持ち主を読める。**ルートより下（banto-hub の `profiles\`・`profiles\<id>` を含む）がジャンクション等を通ると診断ファイルは書かれず**、banto-hub の health は持ち主を「不明」と返し、Desktop→Service の切り替えは完了扱いにならない（その構成は使わない）。非 Windows では、診断ファイルがリンク・ハードリンクなら排他の取得を断る。
- **破壊的変更: ChronoGazer の昇格ヘルパー `chronogazer-elev` の `service-install`・`grant-data-acl` は、データのルートの親のフォルダが無いとき、何も作らずに終了コード 2 で止まるようになった（#642、#628 でこの注記を足した）**。以前は `create_dir_all` で親から作っていた。無いデータのルート・`secrets\` は、確かめ済みの親のフォルダの中に相対で作る（#626 の banto-hub-elev の `grant-profile-acl` も同じく、ルートの親が無いと何も作らずに断る形に変えている）。途中のフォルダがジャンクションでも、外にフォルダを作ってから断ることはなくなった。**管理者は、`CHRONOGAZER_ROOT`（またはマシンの ProgramData）の親のフォルダを、信頼できる形で先に用意してから実行する**（例: `CHRONOGAZER_ROOT=D:\ChronoGazer` なら `D:\` が要る。既定の `%ProgramData%\ChronoGazer` は親の ProgramData が必ずあるので影響しない）。親から自動で作る形には戻さない。
- `chronogazer-server` の終了で `run\endpoint.json` を消せなかった（読み取り専用・ACL・共有違反など）・読めなかった・中身を読み取れなかったときに、ログとコンソールに 1 行出すようにした（#599）。以前は黙って成功扱いだった。終了コードは変えない（残ったファイルは書いたプロセスが終わっているので、シェルは古いものとして読み飛ばし、次の起動が置き換えを試みる）。読み取り専用の属性・権限のように原因が続くと置き換えも失敗するので、1 行には OS のエラーと、属性・権限を確かめて手で消す案内を入れる。所有者を確かめられないファイルは消さない。
- ChronoGazer のこの PC からの接続（`localDesktop`）の並行の直し 2 件（#601）: 同じ PC から上限（16）を超えて同時に発行したとき、先に発行した分の `login` の監査の行が欠けることがあったのを直した（監査を発行の時点で決まる kind と role で残す）。`PUT /api/settings/auth` の応答は、並行する別の要求の値ではなく、その要求が保存した `localGrant` と対応する `localGrantRestartRequired` を返すようにした。
- ChronoGazer のサービス接続の画面とログの軽い改善（#612）: ログイン画面の「単体ブラウザ（デモ）モードは admin / admin」の案内を単体ブラウザ（デモ）だけに出す（サービスの画面・LAN・デスクトップでは出さない）。起動時にサービスの画面へつないだときも「サービスへつなぎました（ポート N）」をログに出す。サービスに接続できない画面の説明で、接続先（`run\endpoint.json`）が見つからないときは起動・停止の途中などを先に挙げ、権限の可能性は断定せず最後に添える。
- banto-opcua の固定先を、banto-opcua#20 の PR ブランチの先端 `c123d6f` から、squash マージ後の main のコミット `d6e0291` に付け替えた（#633）。2 つのコミットの tree は同じ（`721c76e`）で、ビルドされる中身は変わらない。PR ブランチが消えても、キャッシュのない環境で `cargo fetch` できるようにするため。
- **挙動の変更**: OPC UA を有効化・再設定する `PUT /api/opcua-settings` は、設定を保存して listener の停止・起動を始めたらすぐ返るようにした（#634 の PUT の非同期化。鍵を保存して起動を速くする banto-opcua の `with_pki_dir` の採用は #634 に残る。以前は listener の起動の完了まで数秒〜10 秒超待たされ、bind に失敗しても 200 だけが返って失敗が見えなかった）。200 は「保存した」までを意味する。listener の状態（`stopped`・`starting`・`running` と endpoint・`failed` と理由）は新しい admin 限定の `GET /api/opcua-status` と、設定画面の OPC UA の欄に出る。起動中に次の保存（有効・無効・設定の変更）が来たら後の保存が勝ち、古い起動の結果は状態を上書きせず、開いた listener は閉じる。同じ設定の保存は、失敗していれば再試行になる。Hub の起動時の復元はこれまでどおり起動の結果まで待つ（上限 120 秒）。起動の同期の処理（鍵の生成）は blocking 用のスレッドで行い、async の worker を塞がない。起動処理が panic したら `failed`（理由つき）になる。
- **挙動の変更**: 接続・グループ・タグの作成と改名（グループの付け替えを含む）で、外部名（`接続.グループ.タグ`）が既存のタグと重なるなら、検証エラー（422、項目 `name`）で断るようにした（#635）。名前にはドットを使えるので、接続 `a.b`/グループ `c`/タグ `d` と 接続 `a`/グループ `b.c`/タグ `d` はどちらも `a.b.c.d` になり、後から入った方だけが外部名で引け、もう一方は REST・WebSocket・MQTT・gRPC・OPC UA から参照できなくなっていた。エラーの文言はどの既存のタグと重なるかを示す。REST・MCP・未適用キューの適用・一括作成／更新・設定パッケージの取り込みのどれも同じ検証を通る。書き込みが新しく生んだ重なりだけを断り、既にある重なりは断らない（起動も止めない）: catalog を作るときに検出し、外部名で引けなくなっているタグを `[WARN]` の行に出す。catalog の一覧（`/api/v1/tags` など）に、重なった外部名が 2 回出ることも無くした。
- **挙動の変更（出力・ログの文言が中心。終了コード・ACL の中身・登録の状態は変わらない。例外が 2 つ: サービスの DACL は ACE が既にあるとき書き込みを省く、共有 crate の公開 API の戻り値・variant が変わる）: chronogazer-elev の出力・ログの文言を操作の結果に合わせた（#628、B3-3b の実機確認の気づき 6 点）**:
  - 新規の登録で、PRESHUTDOWN の行を「Windows サービス 'ChronoGazer' を登録しました」の後ろ（表示名・実行ファイル・起動種別の次）に並べた。
  - `service-install`・`grant-service-acl` の 2 回目以降は、サービスの DACL に Operators の ACE が既にあれば「足しました」ではなく「既にあります（変更していません）」と出し、同じ相手の別の権利を置き換えたときは「置き換えました」と出す。**既にあるときはサービスの DACL への書き込みも省く**（今と作り直した DACL の ACE の並びが順序まで同じときだけ。制御フラグは無視）。**共有 crate `banto-service-elev` の公開 API `grant_service_operators` の戻り値が `()` から `ServiceAclOutcome`（`Added`／`Replaced`／`AlreadyPresent`）に変わった**（banto-hub は、サービスの DACL に ACE が既にあるとき書き込みを省く。表示の出し分けは下の #658）。
  - 既に登録されているときの最後の行は「登録しました（手動開始）」ではなく「登録は済んでいました（今回は登録していません）」（`chronogazer-server install` も同じ）。
  - 作った直後の確かめで断ったときの「作りましたが、確かめが通らなかったので残っています」は、開いたフォルダの本当の場所を出す（期待のパスと違うときは期待のパスも添える）。
  - サービスのログの停止の案内に、`ChronoGazer Operators` のメンバーも `Stop-Service` で止められることを入れた。
  - 未登録のときの `service-uninstall`（`chronogazer-server uninstall` も）の理由を、英語の「IO error in winapi call」ではなく「サービス 'ChronoGazer' は登録されていません（解除するものがありません）」にした（終了コード 2 は同じ）。**共有 crate `banto-service-control` の `UninstallError` に `NotInstalled`（Win32 の番号 1060。文字列は解析しない）を足した**。`Open` の理由には OS の番号つきの文言が入る。Hub・sink の解除も未登録を型で見分け、Hub は「既に未登録です」、sink は「登録されていません」と出す。
- **挙動の変更（終了コード 1 つと出力 1 行）: サービス ACL・解除の文言と判定の直し（#658。#657 のレビューの指摘）**:
  - `banto_service_elev::grant_service_operators` の `ServiceAclOutcome` に `Reordered` を足し、`Replaced` は「今ある Operators の ACE が作り直した DACL から消えた」ときだけにした。判定は純関数 `classify_dacl_change`（Operators の SID を引数に取り、Operators の ACE だけを集合として比べる）で、ほかの相手の ACE が並べ直された・まとめられた・拒否の ACE が消えた、では `Replaced` と言わない。継承・条件つき・拒否の Operators の ACE だけがあるところへ明示の許可を足したときは `Added`。Operators の ACE は変わらず DACL のほかの部分（並び・重複）を書き直したときは「足しました」ではなく「…が既にあります（DACL を正規の形に整え直しました）」と出す（書く側に倒すのは今のまま）。
  - banto-hub-elev の `grant-service-acl` も結果を出し分ける（足しました／置き換えました／既にあります（変更していません）／整え直しました）。以前は 1 行も出さなかった。`service-install` の中の手順も同じ。
  - chronogazer-elev の `service-uninstall` は、サービスを開けなかった（権限不足・SCM の不調。`Open`）ときを終了コード 1 にした（以前は未登録と同じ 2）。2 は未登録（`NotInstalled`）だけ。
  - banto-hub の `service-uninstall` の `Open` の理由は「見つかりません（既に未登録の可能性）」ではなく「を開けませんでした: OS の理由」（sink・chronogazer と同じ形）。
  - Win32 の `ERROR_SERVICE_DOES_NOT_EXIST`（1060）の定数を `banto_service_control` の 1 か所にまとめた。
- ChronoGazer の昇格ヘルパーの内部の整理（#628、#646 のレビューの Nit。挙動は変わらない）: `create_in_parent` のエラーを enum に、`grant-data-acl` の段の親を種類から明示的に選ぶ、`banto-secret-store` の相対で作る・開く操作の失敗の API 名を作る・開く・フォルダ・ファイルで分けた（`CreateChildDir`／`OpenChildDir`／`CreateChildFile`／`OpenChildFile`）。
- 小さな直し（#654）: banto-hub の設定画面の OPC UA の状態の読み直し（`OpcUaStatusPoller`）は、`stop`（画面を離れる）を最後の決定にした。保存（PUT）を待つ間に画面を離れても、PUT が返った後の読み直しが破棄した画面から再開しない（再開は明示的な `start` だけ）。最初の取得が失敗して状態が無いときも、1 回は読み直す。
- 内部の整理（挙動は不変。エラーの文言だけ中立の形に変わる: elev の stderr・sink・データのルートの作成・API キーの失敗の理由。#623 PR-1a）: `banto-secret-store` の `acl`（ディレクトリの DACL・辿らずに開くハンドル）と `guard`（昇格ヘルパーの確かめ）を、新しい共有 crate `banto-safe-root` へ丸ごと移した（エラーは `SafeRootError` に切り出し、文言は製品に依らない中立の形にした。`banto-secret-store` の `SecretStoreError` は `Root(SafeRootError)` で包む）。`DirAccess`・`InstallUserSid` は `banto-secret-store` からも引き続き公開する。旧い `banto_secret_store::acl` の互換の再公開は作っていない。
- 内部の整理（挙動は不変。#623 PR-1d）: 共有のサービスランナー `banto-service-control` に、SCM がサービスへ渡す開始の引数（`ServiceContext::start_args`、`ServiceMain` の argv）、START_PENDING の進み具合の報告（`report_start_progress`。Running を報告せずに STOPPED へ終わる道も扱える）、引数つきの開始（`ServiceManager::start_with_args`。Operators の権利 `START`・`QUERY_STATUS` だけで呼べる。引数があるときは停止中のときだけ要求し、他の状態は `InvalidState` で断る）、照会の結果の `checkpoint`・`wait_hint`・終了コード（`pending_progress` で「進んでいる間は待つ」判断）を足した。Hub・sink・ChronoGazer の今のサービスは引数を見ず、START_PENDING を報告しないので、挙動は変わらない。

## v0.2.0-alpha.30 — 2026-10-16（アルファ）

- banto-hub の現在値で NaN・正負の無限大と、bit の 0/1 以外の値を欠測（`null`）・品質 Bad として返すようにした（#615）。REST・WebSocket・gRPC・MQTT・MCP と演算入力で共通。将来の OPC UA（#201）も同じ読み取り契約を使う。従来 Good として返っていた不正な数値・bit も Bad になる。値が欠けているサンプルも、生の品質が Good・Stale であっても Bad にする。演算タグ自身の不正な出力も Bad として依存先へ伝え、正常な値に戻れば復旧する。既存の試行時刻は変えない。

## v0.2.0-alpha.29 — 2026-10-05（アルファ）

banto v3.0.1（2026-10-05、patch。公開 API の追加・削除・改名なし）に追従した（Rust の `banto-*` と npm の `@banto/*` を同じタグに。経路 A）。その後 v4.0.0 を経て、banto v5.0.0（2026-10-06、`SnapshotListResource` の失敗の形の破壊的変更と、`banto-server` の CSP の `connect-src` を要求ごとに広げる API の追加）に追従した。banto-hub への影響は依存の版・監査ログ画面の失敗の扱い・デスクトップ版の `/status` の CSP で、REST の wire・設定・DB は変わらない。ただし、その後に入ったしきい値の除去（#533）は、タグの REST/MCP の wire・CSV・設定パッケージ・DB（`tags` の列）と収集の動作（しきい値のイベントを出さない）を変える（下の banto-hub の節）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。alpha.28 の「旧形式の DB は起動を拒否する」はそのまま（上げる手順は alpha.28 の節）。

### 変更（ChronoGazer。banto-hub の配布物には入らない）

- 保護画面（`/monitor` など）を直接開いたとき、サーバーに届かない間も真っ白にならず「起動中…」→「サーバーに接続できません」＋「再接続」が出るようにした（banto #321、経路 B。`startupGate.ts`・`isBantoReady()`・ルートのレイアウトを admin-template v3.0.1 から写した）。再接続するとその保護画面がそのまま開く。banto-hub は起動判定をせず `server` 固定（`bantoReady` は待つ処理を持たない）なので、この修正は不要で取り込んでいない。
- ChronoGazer を SvelteKit 3（`@sveltejs/kit` 3・`@sveltejs/adapter-static` 4）と TypeScript 6 に移行し、npm の `@banto/*` を banto v4.0.0 に上げた（banto #325 の経路 B: `svelte.config.js` を廃止して `vite.config.ts` に、`$lib` → `#lib`、ナビ・設定カテゴリの表の `AppPath` / `resolveAppPath()`（アプリ内の遷移先 `goto()`・`redirect()`・`href` もすべて `resolveAppPath()` 経由）、閲覧公開のガードを上流の形に、`invalidateAll()` → `refreshAll()`、`error(status, message, …)`。あわせて #326 の `navigationSettled.svelte.ts` を写し、ナビゲーションの途中で配線①の再 load を始めない）。Rust の `banto-*` は v4.0.0（版数のみ、両アプリ共通）。banto-hub も同じ版で移行した（下の banto-hub の節）。
- 監査ログ画面のブロック読み込みを banto の `SnapshotListResource` に寄せ、画面を admin-template の形にした（banto #248。自前の `auditBlocks.ts` を削除。`/events` の `blockCache.ts` も、下のイベント一覧の移行で削除した）。剪定の `deletionEpoch` でも失効を見る、「再読み込み」は処理中でも押せる、選択中の行を強調する。
- 前回の公開（alpha.28）以降に main に入った ChronoGazer の変更: users/settings/audit/backup のサービスと REST ルーターを banto v3.0.0 のものに置き換えた（#498。banto v2.1.0 の #277・#278・#280）、LAN 設定の適用を banto の形にし閲覧公開（grant `publicViewer`）を使えるようにした（#499。#287・#288・#294）、起動時の環境判定を banto の形にした（#501。届かないときは demo に落とさず起動待ちで再試行する。#286）。ChronoGazer は 0.1.0 のまま。
- デスクトップ版の窓（WebView）に CSP を設定した（#505。`tauri.conf.json` の `app.security.csp`。組み込みサーバーの応答の CSP（#500）に Tauri の IPC の `connect-src ipc: http://ipc.localhost` を足しただけの、admin-template と同じもの）。リリース相当のビルドで全画面・アクリル効果・旧形式の DB のエラーの窓に違反が無いことを確かめた。`tauri dev`（Vite の devUrl）では窓の CSP は掛からない（Tauri の仕様）。
- 監査ログ画面を banto v5.0.0 の `SnapshotListResource` の API に寄せた（#511 の回避策の撤去）。読み取りの上限（15 秒）はリソースの `requestTimeoutMs` に渡し、取得関数の側の二重の上限（`runWithLimit`）をやめた。上限切れ・境界の食い違い・応答の形の不正の文言は `messages` で日本語にし（英語の固定文との文字列比較をやめた）、画面の失敗表示は `failures` の最も前のブロックの失敗から出す（admin-template v5 と同じ）。トーストと失効の案内は従来どおり。収集・Hub の設定画面のポーリングが使う `runWithLimit`（`hubAdmin.ts`）は残す。組み込みサーバーの応答の CSP は厳格なまま（ChronoGazer の窓は Tauri のアセットを表示し、組み込みサーバーの画面へは移らないため）。
- ChronoGazer の閲覧公開（grant `publicViewer`）の E2E を足した（#507。`pnpm e2e:public-viewer`、`BANTO_VIEWER_PUBLIC=1` の別の `banto-serve` をポート 8804 で起動。ログインせずに監視・ヒストリカル・イベントが開く、それ以外は監視へ戻される、サイドバーは許可した項目だけ、ログインで通常のセッションに切り替わる）。CI の e2e-chronogazer ジョブで `pnpm e2e` の後に走る。製品コードの変更なし。
- ChronoGazer に未保存の入力の確認（`beforeNavigate`）を足した（#508、経路 B。admin-template の `unsavedChanges.ts` と `@banto/forms` の `guardUnsavedChanges` / `UnsavedChangesNotice` を写した）。タグ設定（PLC接続・収集グループ・タグの新規作成と編集）・ユーザー管理（新規作成・編集・パスワードのリセット）・設定（アカウントのパスワード欄・接続・セキュリティ・データの保持ポリシー・Hub接続）で、入力したまま別の画面へ移ろうとすると確認が出て、「キャンセル」で留まる（入力は残る）・「OK」で移動する。画面には「未保存の変更があります」の表示と、設定の保存型の画面には「変更を取り消す」を出す。ログイン画面への移動（ログアウト・別のユーザーのログイン）は確認しない。タブ・ウィンドウを閉じる／再読み込みはブラウザの確認になる。**Tauri のウィンドウを閉じるときの確認は入れていない**（別に決める）。
- イベント一覧（`/events`）のブロック読み込みも banto の `SnapshotListResource` に寄せ、自前の `eventBlocks.ts`・`blockCache.ts` を削除した。「読み取れませんでした（0件ではありません）」の注記と往復の失敗の赤字は従来どおり出し分け、トーストは出さない、「再読み込み」は処理中でも押せる。
- トーストとコマンドパレットの表示部を banto v6.2.0 の `@banto/ui`（`createToastStore()`・`ToastHost`・`CommandPalette`）に寄せ、自前の `ToastHost.svelte` とパレットの表示・操作のコードを削除した（banto #220 段階 3）。コマンドの一覧・検索（admin-core の `searchCommands`）・最近使った記録はアプリ側のまま。見える違い: トーストの読み上げ領域が `error`・`warning`（`role="alert"`）と `success`・`info`（`role="status"`）の 2 つに分かれ、種類ごとに背景が色付きになった。パレットは開いている間 Tab が外へ出ず、閉じると開く前の要素へフォーカスが戻り、フォーカスが外にあっても Esc で閉じる。選択行の色は `--banto-surface-hover`。
- ChronoGazer のタグ設定で、しきい値（LL/L/H/HH）を画面・REST・Tauri から設定できるようにし、タグの更新で楽観ロック（`expectedRevision`）を効かせた（#525）。これまでは `TagPayload` が常に `None` を渡していたため、しきい値を設定する手段が無く、更新で既存のしきい値が消え、同時編集は後勝ちで上書きされていた。`PUT /api/tags/{id}` は banto-hub と同じ**全項目置換**で、しきい値を省略した更新は既存のしきい値を消す（画面は常に今の値を送る）。他の人が先に更新していたタグを古い版で保存すると、REST は `409`（本文は `field_errors` の `expectedRevision`）、Tauri は同じ形の検証エラーで拒否し、画面は再読み込みを促す案内を出して一覧を最新にする（入力中の値は残す）。大小関係（LL <= L <= H <= HH）の検証は `banto-tags` のまま、理由は各欄の下に出る。収集中の収集には自動では反映されず、「収集を再起動」で反映される（従来どおり）。
- ChronoGazer に**表示グループ**（監視画面の表示の単位。収集グループとは別物）のデータモデル・CRUD・グループ設定画面（`/groups`）を足した（#393 = #524 の段階 1、R1-B の残り）。1 グループに最大 8 本のペン（タグの参照 + 色）と表示種別（トレンド / デジタル / バー / 計器）を持ち、グループは最大 16 個。種別ごとの表示属性は閉じた集合で、今はトレンドの既定時間窓（1 分〜1 時間、既定 10 分）だけ。テーブルは app 固有の migration `0101_display_groups.sql`（新規。既存の migration は変えていない）。REST（`/api/display-groups`・`/api/display-groups/{id}`・`/api/display-groups/order`）と Tauri（`display_groups_*`）の両経路で、読み取りは viewer 以上・変更は editor 以上、変更は監査（`resource: display_groups`）に残る。検証はサーバー側の 1 関数（`validate_display_group`）だけで、データの形は JSON でそのまま往復できる（段階 3 の関所・段階 5 の AI はこの形のまま使う）。更新は楽観ロック（`expectedRevision`。古い版は REST が `409`）で、更新の本文の `sortOrder` は無視する（並べ替えは `/order` だけ）。**しきい値はタグ定義の属性**なので表示グループには持たず、画面は各ペンのタグのしきい値を読み取り専用で出すだけ（2026-10-08 オーナー決定）。**ペンに割り当てたタグは削除できなくなった**（REST・Tauri とも、参照元のグループ名つきの検証エラーで拒否する。改名は通る）。監視画面での描画は R1-D（段階 2）で、まだ入っていない。
- ChronoGazer の監視画面（`/monitor`）に、表示グループのタブとデジタル表示を足した（R1-D の D-1）。グループは表示の並びでタブに並び、選んだグループは URL の `?group=<id>` に載る（`/monitor` だけで開くと、この端末で最後に見たグループ、無ければ先頭）。コマンドパレットに「グループ: ◯◯ を表示」が並び、どの画面からでも切り替えられる。デジタル表示はペンごとに現在値を大きく出し、単位・品質（色と文字）・しきい値（タグに登録されている H/HH/L/LL。色と文字）を添える。**値が無いときは 0 ではなく「—」**で、設定が不正で外したタグは「設定不正（収集対象外）」とタグ設定へのリンク、現在値に無いタグは「未収集（無効、または収集の再起動で反映）」、通信エラー・更新停止では最後の値を出さずに、最後に使える値を受け取った時刻（一度も無ければ「受信した値はありません」）を添える。現在値は REST / Tauri のポーリングで、周期は表示中のグループの収集周期の最短（500ms〜5s に丸める）。グループが無い・グループを読めない・収集が動いていない・現在値を取得できていない（いつの表示かを添える）を別々の表示にした。バー・計器・トレンドの種別は「この表示種別は準備中です」（D-2/D-3）。2026-10-08 のオーナー決定（Q1〜Q9、docs/archive/r1-plan.md の R1-D の節。後で変える可能性あり）に従う。現在値の応答（`GET /api/collect/values`・Tauri の `collect_values`）に `lastGoodMs`（最後に品質 good・有限値を受け取った時刻。通信エラーの間は進まない。一度も無ければ `null`）を足した。既存の `ptimeMs` は読みに行った時刻のままで、通信エラーの間も毎周期進む（`banto-collect` の現在値キャッシュが `last_good_ms` を持ち、`snapshot_readings()` で返す。`CurrentSample` と banto-hub は変えていない）。それ以外の API は足していない。
- ChronoGazer の監視画面にバー表示と計器表示を足した（R1-D の D-2）。バーはペンごとの縦の棒に目盛・しきい値（H/HH/L/LL。今はタグのしきい値で、#532 で記録計の側の設定に移す）の印・値の文字を添え、計器は banto の `Gauge`（v6.3.0）をペンごとに置く。レンジはタグの工学値レンジ（スケーリングの工学値 下限・上限。逆向きでも小さい方が下端）→ 無ければしきい値の LL..HH → どちらも無ければ「レンジ未設定（タグ設定で工学値レンジを入れてください）」とタグ設定へのリンク（閲覧公開ではリンクを出さない。値の文字は出す）。色は HH/LL が danger、H/L が warning で、文字（「HH 上上限以上」など）も添える。**値が無いときは棒・弧を描かず「—」**で、理由の文言（設定不正・未収集・通信エラーと最後に受け取った時刻）はデジタルと同じ。レンジの外の値は棒を端に丸め、「レンジ上限超え / 下限未満」を文字で添える。トレンドは「この表示種別は準備中です」のまま（D-3）。API は足していない。
- ChronoGazer に直近の履歴の読み出し口を足した（R1-D の D-3a。リアルタイムトレンドの初期窓用で、R2 のヒストリカルからも使う。画面は D-3b）。REST `GET /api/collect/history?tagIds=1,2&fromMs=&toMs=&bins=` と Tauri の `collect_history`（`tagIds`・`fromMs`・`toMs`・`bins`）で、viewer 以上・監査しない。応答は他の収集の読み出しと同じ `Readout` で、`ready` の中身はタグごとの系列（要求順。`tagId`・`simulation`・`binMs`・`points`）とレジストリに居ないタグの `unknownTagIds`。各点は `banto-tsquery` の間引き結果の最小・最大（`tMs`・`min`・`max`）で、**欠測と非有限の値は `null`**（0 ではない）。収集が止まっていても読める（`notRunning` は返さない）。データファイルか設定 DB を読めなかったとき・10 秒で終わらなかったときは `unavailable` で、理由（ファイルのパスを含みうる）は返さない。上限はタグ 8 本・期間 1 時間（両端を含む）・`bins` は 1〜2000・タグの本数 × `bins` は 8000 以下で、外れると検証エラー（REST は 422、数値でない値は 400）。返る点は系列ごとに必ず `bins` 以下（記録された周期より密に行があるときはサーバーが区間の最小・最大に畳む）。収集グループをまたぐタグはグループごとに読んで並べ直す。**タグを別の収集グループへ移す前の区間は欠測になる**（今の所属グループだけを読む割り切り）。開始時に外したタグ・シミュレーション接続のタグは記録が無いので `null`（シミュレーションは系列の `simulation` で分かる）。収集の操作キューは通らない（データファイルを直接読む）。直近 1 秒ほどは書き手の flush 前でまだ無いことがある。
- ChronoGazer のしきい値（H/HH/L/LL）を、タグ定義の列から**記録計の側のタグごとの設定**に移した（#532、2026-10-08 オーナー決定: しきい値はデータ点の性質ではなく使う側の設定）。置き場所は ChronoGazer の DB の新しい表 `recorder_tag_settings`（app 固有の migration `0102_recorder_tag_settings.sql`。既存の migration は変えていない）で、**既定は設定なし**（設定の無いタグは色・帯・しきい値のイベントを出さない）。REST（`GET /api/tag-thresholds`・`GET|PUT /api/tag-thresholds/{tagId}`）と Tauri（`tag_thresholds_list|get|update`）の両経路で、読み取りは viewer 以上・保存は editor 以上、保存は全項目置換・楽観ロック（`expectedRevision`。古い版は REST が `409`）・監査（`resource: tag_thresholds`）。検証（大小関係 LL <= L <= H <= HH・文字列タグには付けない）は banto-tags と同じ規則。タグを削除すると、そのタグのしきい値も消える。**画面**: タグ設定画面（`/tags`）のタグの編集ペインの下の「しきい値（記録計の設定）」のフォームで、タグの定義とは別に保存する（「しきい値を保存」。新しいタグは作成した後に行を選んで設定する）。保存の意味は従来と同じで、収集への反映は「収集を再起動」（保存時のトーストでも案内する）。監視画面（デジタル・バー・計器）とグループ設定画面はこの設定を読む。**収集のしきい値のイベントに、判定に使ったしきい値（その段の値）を残す**ようにした（`collect_events.limit_value`。イベント一覧の「水準」に `H 80 以上` / `H 80 から復帰` のように出る。#532 より前の行は段の名前だけ）。**タグの REST・Tauri はしきい値を受け取らなくなった**（`thresholdH` などを値付きで送ると検証エラー。`null` は通る）。**既存のしきい値（タグの列の値）は移さない**（既存の DB は壊してよい - オーナー決定。必要なら画面で入れ直す）。banto-tags の列と banto-hub のしきい値は #533 で外す。
- 保持期間（`retention.days`、既定 90 日）を過ぎた時系列データファイルを自動で消すようにした（#538）。起動時に 1 回、その後は日付が変わるたびに 1 回、`banto_tstore::prune_files` で消す（`chronogazer_core::retention`）。今日のファイルは日数に関わらず残し、書き手が今開いているファイル（書き込みの失敗で日付の切り替えができていない間の古い日付のファイル）も消さず（書き手のロックの下で消す）、設定を読めなかったときも既定値に倒さず消さずに次の確認でやり直し、無制限・想定外の値のときは消さずに飛ばす。保持日数は掃除のたびに設定から読み直すので、変更は次の掃除から効く。以前は何も消さず、データファイルが増え続けてディスクを埋めるおそれがあった。
- ChronoGazer の監視画面にリアルタイムトレンドを足した（R1-D の D-3b。§3.2 の 4 種がそろった）。banto の `LineChart`（`gaps: 'break'`・開いた帯）で、行はサーバーの時計で固定の刻みの格子に載せる（x が順序付きのカテゴリなので、格子でないと時間が歪む。刻みはポーリング周期の 2 倍以上・行数が描画幅と履歴の上限以下）。初期窓は D-3a の直近の履歴（間引いた最小・最大の**中点**を 1 本の線で描く。書き手の flush を待って 2 秒後に 1 回読む）で、以後は現在値のポーリング（D-1 のものを使い回す）で書き足す。値の無い刻みは `null` で線を切る（0 にしない。収集を止めていた間も切れる）。Y 軸は左の共通 1 本・自動スケールで単位は凡例に（Q7）、線の色はペンの色の枠。しきい値の帯（HH..+∞ 危険・H..HH 注意・LL..L 注意・-∞..LL 危険、記録計の側の設定 #532）は選んだ 1 ペンだけ（既定はしきい値のある最初のペン、凡例のペンを押して切り替え、Q5）。時間窓は端末ごと（localStorage、グループの定義には書かない、Q4）。履歴を読めない・登録の無いタグ・シミュレーション接続のペン（「シミュレーション接続の値は記録されないため、再読み込みで履歴は消えます」）は注記で出し、ペン・単位・窓・値の範囲・帯は画面外の文でも読める。グループ・窓・刻みが変わったら飛行中の履歴を abort して捨てる（グループをまたいで線を持ち越さない）。
- ChronoGazer の監視画面の完了条件を確かめるテストを足した（R1-D の D-4。製品のコードは変えていない）。E2E `user-simulator-disconnect.spec.ts` は開発用 PLC を自分でポート 8806 に起動し、収集中に止めて「—」・「通信エラー」・最後に受け取った時刻が出ること、トレンドの線が切れること、起動し直すと値が戻ることを確かめる。閲覧公開の E2E に、4 種（デジタル・バー・計器・トレンド）が閲覧者にも描かれ、本文に設定画面へのリンクが出ないことを足した。R1 のミニソークのハーネス `apps/chronogazer/core/tests/mini_soak.rs`（`#[ignore]`）を足し、30 分の結果を docs/archive/r1-plan.md に記録した（行数は目安 ±0、行の抜け 0・`null` 0・読み取りの失敗 0、working set は 10 分以降 14.8〜15.8 MiB で横ばい。現在値と履歴を並行に読んで、履歴の所要は最長 34ms）。
- ChronoGazer の監視画面で、**bit のタグを既定で `True` / `False` と表示する**ようにした（#551、2026-10-09 オーナー決定。実機の目視で、bit が 0 / 1 の数値で出て、バー・計器が「レンジ未設定」になっていた）。デジタルは `True` / `False`（品質・しきい値の出し方は従来どおり）。バー・計器は工学値レンジが無くても 0〜1（`False`〜`True`）を既定のレンジにして「レンジ未設定」にせず、目盛は `False` / `True` の 2 本。トレンドは線を 0 / 1 の段差のままにし、グループの全ペンが bit のときだけ縦軸の目盛を `False` / `True` にする（bit とほかのタグが混ざるグループは数値のまま、画面外の説明文で `0 が False、1 が True` と補う）。表示グループ設定のプレビューも同じ部品なので揃う。表記の切り替え設定（オン / オフ など）は作っていない。API・DB は変わらない。
- ChronoGazer のトレンドのツールチップを、縦軸とは別の書式にした（2026-10-10、tyaro/banto#376・banto v6.5.0 の `LineChart` の `formatTooltip`）。bit のペンは、bit と数値が混ざるグループでも `False` / `True` で出し（これまでは 0 / 1）、履歴の区間の中点（その区間に 0 も 1 もあった）は `False / True` で出す（全ペンが bit のグループでは、これまで縦軸が 0 / 1 以外を空にするためツールチップも空だった）。数値のペンと縦軸・`includeY` は変えていない。
- **レジストリに Hub 経由の接続の種別 `hub` を足した（#383 段階3 の P2、2026-10-10 オーナー決定 H1・H5）。スキーマと検証だけで、画面と収集はまだ**: 共有の `banto-tags` の `plc_connections.protocol` に `hub` を足した（migration 0019。表の作り直しで、既存の接続・グループ・タグの行・制約・索引・採番位置は保つ。起動時に自動で当たる）。`hub` 接続は Hub をデータ源とする接続で、接続先とキーは ChronoGazer の設定 `hub.record` が持つので、`host`・`port`・ユニット ID・ワード順・シミュレーションは保存時に空・既定値に揃える。**`hub` 接続はレジストリに 1 つまで**（Hub は 1 つ。部分一意索引で強制し、2 つ目は `protocol` の項目エラー）。その下のタグの `address` は Hub のタグの**外部名**（`接続名.グループ名.タグ名`。ドットが 2 つ以上・カンマと制御文字なし・302 文字まで）で、データ型は数値と bit（64bit 型も可。文字列は不可）、**書き込み可にはできない**（Hub 経由の書き込みはしない）。配下にグループがある接続を `hub` と他のプロトコルの間で切り替えること、タグのあるグループを `hub` 接続と他の接続の間で移すことは断る（アドレスの意味が変わるため）。収集の開始は、`hub` 接続を「Hub 経由の接続からの収集にはまだ対応していません」（`hubSourceNotYetCollected`）で外し、その下のグループ・タグも連鎖で外して、PLC 直結の側はそのまま動かす（#414 と同じ。Hub のサンプラーは P3）。ChronoGazer の REST・Tauri は `hub` 接続の作成をまだ受け付けない（作成の導線は P4）。
- **Hub 経由のタグを、PLC 直結のタグと同じ収集エンジンで記録するようにした（#383 段階3 の P3、2026-10-10 オーナー決定 H2〜H5）。タグを「Hub から」登録する画面（P4）はまだ無い**: `banto-collect` に外部ソース（`ExternalSource`）の接続タスクを足し、`protocol = hub` の接続のタグを ChronoGazer の Hub 購読が保持する最新値から収集グループの周期ごとに読んで、同じ日次の tstore ファイル・同じ書き手・同じイベント・同じ品質で記録する（現在値・履歴・イベントの読み出しも同じ口）。購読するタグは設定画面の選択と、収集の開始のたびにレジストリの hub タグの外部名から作る需要の和集合（需要は設定に保存しない。停止で取り下げる）。開始時に Hub のタグ一覧と突き合わせ、Hub から消えたタグは `hubTagNotFound`、データ型が変わったタグは `hubTagTypeChanged` でそのタグだけ外して残りを動かす。Hub が Live でない間は全タグ Bad で null を記録し、Hub の接続キーで `plc_connected` / `plc_disconnected` / `plc_reconnected` を出す（PLC 接続と同じ意味。新しいイベントの種類は足していない）。購読は on-change なので、Live かつ good の定常値は値が来なくても周期ごとに記録して Good のまま（Hub の時刻 `t` で鮮度を判定しない）。Hub の `stale` は Stale（記録は null）、`bad`・未知の品質は Bad、~~`value_source` が `simulation`・`derived_simulation`（と未知の出所）の値は現在値には出るが記録しない（#413 と同じ）~~（P5 で替えた。次の項目）。記録時刻はこの PC の時計。Hub を持たない `banto-serve`（OS キーリングが無い）では hub 接続を `hubSourceUnavailable`、Hub に未接続なら `hubNotConfigured` で外す（P2 の `hubSourceNotYetCollected` は廃止）。Hub 経由の書き込みはしない。終了時は収集を止めてから Hub の購読を止めるようにした（逆順だと終了のたびに Hub 接続の切断が記録される）。banto-hub は Hub 経由の接続を作らないので挙動は変わらない（厳格な組み立ては引き続き断り、文言だけ「この実行形態では Hub 経由の接続から収集できません」に変わった）。
- **Hub のタグを「タグ設定」から登録できるようにした（#383 段階3 の P4、2026-10-11 オーナー決定）。購読するのは登録したタグになり、Hub 接続の画面のタグ選択は無くなった**: `/tags` のタグの節に「Hub から追加」を足した。Hub のタグ一覧を検索・複数選択し、Hub 接続の下の既存のグループか、名前と周期（既定 1 秒）を入れた新しいグループに登録する（編集者以上。`POST /api/tags/from-hub`・Tauri `tags_register_from_hub`、監査あり）。名前・データ型・単位・小数桁は Hub のタグから複製し、アドレスは外部名、書き込み不可、スケーリングなし。登録できるのは数値と bit だけ（文字列などは理由付きで選べない）、登録済みのタグは「登録済み」と出て選べない。登録先のグループで名前が衝突したら**その行のエラーにして何も登録しない**（自動で改名しない。1 回の登録は全部か無し）。Hub 接続（PLC 接続の行、名前「Hub」）は最初の登録で自動で作り、一覧では読み取り専用（ホスト・ポートを出さず、「有効」の切り替えと削除だけ。配下にグループがあれば削除は断る）。Hub 接続を無効にすると、そのタグは PLC 接続と同じく収集から外れ、購読もしない。ダイアログ用のカタログは `GET /api/hub/catalog`・Tauri `hub_catalog`（編集者以上。接続先とキー名は返さない）。REST・Tauri は `hub` 接続の作成・更新・削除も受け付けるようになった（banto-hub は引き続き断る）。**Hub 経由のタグの外部名はレジストリ全体で一意**（「Hub から追加」だけでなく、普通のタグの作成・更新・バッチでも `address` の項目エラーで断る。共有の `banto-tags` の検証と、migration 0020 のトリガ。banto-hub の DB にも起動時に当たるが、banto-hub は Hub 経由の接続を作らないので挙動は変わらない）。**Hub 経由のタグにはスケーリングを設定できない**（共有の `banto-tags` で恒等以外を断る。Hub は工学値を送るので、ここで換算すると二重になる）。タグの編集フォームも Hub 経由のタグではスケーリングの欄を出さない。**購読するタグは「登録済みの Hub 経由のタグ ∪ 収集の需要」**になり（収集を止めていても購読し、「設定 > Hub接続」の「登録済みのHubタグ」に現在値を出す）、収集の開始・停止では購読を張り直さない。登録を変えたときだけ 1 回張り直す（収集中なら数周期のあいだ Hub 経由のタグが Bad になり、切断・再接続のイベントが出る。`banto-tagclient` に接続を保ったまま購読を足し引きする口が無いため。許容）。「設定 > Hub接続」のタグの選択と「選択を保存」（`PUT /api/hub/selected-tags`・Tauri `hub_set_selected_tags`）は外した（収集中に選択を変えるたびに張り直していたため）。以前の選択は自動ではタグにせず、「Hub から追加」が 1 度だけあらかじめチェックし、登録するか「以前の選択を使わない」（`POST /api/hub/legacy-selection/dismiss`）で消える（登録の後の消去は応答を待たせずに裏で行い、その間もダイアログには出さない）。収集の開始時の突き合わせで外したタグ（`hubTagNotFound`・`hubTagTypeChanged`）は収集の需要に残さないようにした（P3 の持ち越し）。ダイアログの中央モーダルは banto-hub の `Modal` と Esc・フォーカスの層の約束を写して使う（未保存の選択がある間は Esc・外側のクリックで閉じず、× は確認）。
- **Hub 経由のタグの監視・履歴・しきい値を結合し、Hub の `value_source` を解釈しないことにした（#383 段階3 の P5、2026-10-11 オーナー決定「Hub 側のシミュレーション値は記録して構わない。アプリケーションごとに責務は完全に分ける。むしろシミュレーション値でちゃんと動作できているか確認できる方が望ましい」）**: Hub 経由の値は `value_source`（`simulation`・`derived_simulation`・未知を含む）に依らず品質だけで扱う（Good なら現在値に出て記録する。Hub の `stale` は Stale + null、bad・不明な品質は Bad、Hub が Live でない間は全タグ Bad + null で、ここは不変）。P3 で「記録しない」としていた `simulation`・`derived_simulation`・未知の出所の値も記録する。ChronoGazer 自身の接続単位のシミュレーション（PLC 直結）は従来どおり記録しない。`banto-collect` の `ExternalValueSource` と `ExternalReading::source` は廃止した。Hub 経由のタグのしきい値（記録計の側の設定）はシミュレーション由来の値でも判定してイベントを出す。画面の表示を Hub にも通る語に直した: イベントの種別は「接続 / 切断 / 再接続」（種別 `plc_*` と API は不変）、イベント一覧と「設定 > 収集」の接続の表は `conn:<id>` / `tag:<id>` ではなく接続・タグの名前（見つからなければキーのまま）、除外の単位「PLC接続」を「接続」に、Hub 系の除外理由（`hubNotConfigured`・`hubSourceUnavailable`・`hubTagNotFound`・`hubTagTypeChanged`）ごとの案内（設定 > Hub接続 / この実行形態では収集できない / 「Hub から追加」で登録し直す）。Hub 経由の接続は再接続の回数を数えないので、`ConnectionStatus::Reconnecting` の `attempt` は 0（`EXTERNAL_RECONNECT_ATTEMPT`）で、画面は「再接続中」とだけ出す（以前は「再接続中（1回目）」のまま固まって見えた）。`/tags` は接続の節・収集グループの接続の欄を「接続」とし、Hub 経由の選択肢を `Hub（Hub 経由）`（生の `hub` を出さない）にし、Hub 経由のグループを選んだタグの作成フォームを編集と同じ Hub 用（外部名・スケーリング欄なし、データ型に「Modbusのみ」を付けない）に切り替える。`banto-serve` に開発・E2E 用の `BANTO_HUB_MEMORY_KEYS=1`（Hub の API キーをプロセス内メモリに置き、収集にも Hub を繋ぐ。既定は不変）を足し、モック Hub 相手の E2E を追加した。banto-hub は Hub 経由の接続を作らないので挙動は変わらない（除外の文言の「PLC接続」→「接続」と、未対応のプロトコルの案内に `hub` が加わっただけ）。
- **ChronoGazer も、DB に書けない・応答しないときの監査を失わないようにした（#437、banto-hub に続く）。** banto v6.5.0 の監査の保留（banto ADR-0019）を配線し、`record` を通る監査（REST・Tauri の両方）は、書き込みを 3 秒で打ち切って DB ファイルの隣（デスクトップ版はアプリのデータディレクトリ、`banto-serve` は `BANTO_DB` のフォルダ）の `audit-spool/<DB ファイル名>/`（DB ファイルごと。同じフォルダの 2 つの DB が保留を共有して、片方の起動時の流し込みがもう片方の監査を取り込まないように。バックアップと同じ分け方）に 1 件 1 ファイルで保留し、DB が戻ると同じ `pending_id` で `audit_log` に 1 件だけ流し込む（`detail.spooled = true`）。流し込みは起動時に 1 回・監査の成功時・30 秒ごと。置き場所を時系列データの `data.dir` ではなく DB の隣にしたのは、`data.dir` が設定で動かせて保留が取り残されるため。保留ディレクトリを作れないときは保留なしで続ける（警告を標準エラー出力に出す）。ChronoGazer にはログファイルが無いので `with_log_sink` は付けない。監査ログ画面に、保留が溜まっている間・失った分があるときだけ警告帯を出す（状態を読めなかったときは「読めませんでした」と、0 件とは区別して出す）（`GET /api/audit-log/spool`・Tauri `audit_spool_status`、admin 限定、`pendingCount`/`pendingOldestTs`/`droppedCount`/`failedCount`）。`chronogazer_core::audit_spool` と `rest/audit_spool_tests.rs`（`audit_log` の表を取り除いて設定を変える → 保留 1 件・`audit_log` 0 行 → 戻して流し込む → ちょうど 1 行・流し直しても 1 行）で固定。
- **同じ DB を 2 つのプロセスで開けないようにした**（#392 A1、2026-10-10）。デスクトップアプリと `banto-serve` が、DB を開く前に単一インスタンス排他を取り、同じ DB の 2 つ目は DB に触れずに終了する（デスクトップは「ChronoGazer は既に起動しています」の窓、`banto-serve` は標準エラーと非 0 終了）。排他の単位は正規化した DB ファイルのパスで、別の DB は同時に動かせる（DB ファイルのパス自体がシンボリックリンクなら起動を断る）。以前は同時に起動すると収集が二重に書き込む既知の制約だった。
- **ウィンドウを閉じても収集を止めず、タスクトレイに常駐するようにした**（#392 A2、2026-10-11）。デスクトップアプリのウィンドウの × は終了せずに隠す（収集・Hub 購読・LAN アクセスは動き続ける。初回だけ「タスクトレイで動作を続けます」と OS 通知で知らせる）。トレイのアイコンの左クリックかメニューの「開く」でウィンドウを戻し、右クリックのメニューに収集の状態を出す。トレイの「終了」は確認の後（収集中なら「収集を停止してから終了」の文言。確認中に収集が始まったらもう一度確かめる）、従来の終了処理（LAN サーバー → 収集の停止と最終 flush・`collection_stopped` → Hub 購読 → DB）を 1 回だけ通して終了し、停止に失敗した・5 秒以内に終わらなかったときはその旨を出してから終了する。OS のシャットダウン・ログオフでも同じ終了処理を通す。2 つ目の起動は既存のウィンドウを前に出して終わる（`tauri-plugin-single-instance`。起動を止めてエラーの窓を出しているときはその窓を前に出す）。ログオン時の自動起動は無い（従来どおり）。
- **トレイの左クリックで窓を戻すのを、ChronoGazer と banto-hub で揃えた**（#392 A2、2026-10-12 オーナー決定）。Windows の慣習どおり、左クリックでメインのウィンドウを戻し、右クリックでメニューを出す（banto-hub は今まで左クリックでメニューが出ていた。メニューの中身は変わらない）。あわせて banto-hub の「アプリを終了」も、確認中・終了処理中にもう一度押しても確認を重ねない（収集していない文言で同意した後に収集が始まっていたら、黙って終了せず「収集中」の文言でもう一度確かめる。確認文と終了処理は従来のまま）。OS のサインアウト・シャットダウンで banto-hub のデスクトップシェルが `RunningHub::shutdown` を通らない件は別 issue（#586）で扱う。
- **トレイの「終了」で、同意した後に始まった収集を黙って止めないようにした**（#392 A2 レビュー、2026-10-12。ChronoGazer と banto-hub の両方）。「収集していない」文言で同意してから終了が確定するまでの間に、LAN の REST・MCP・Tauri・自動開始から収集が開始されると、新しく始まった収集を再確認なしで止めて終了しうる隙間があった。同意を受けた時点で収集側に「終了の受付」の印を立て、開始の受付と同じロックの中で状態を読むようにした（直前に開始されていれば「収集中」の文言でもう一度確かめ、印は下ろす）。印が立った後の開始は明示的なエラーで断る（banto-hub: `POST /api/collection/start`・`start-all-simulation`・走行中の `PUT /api/collection/mode` は `409`（本文は共通のエラーの形 `{ kind: "other", message }`）、MCP の `set_collection` はツールエラー。ChronoGazer: `POST /api/collect/start`・`restart` と Tauri の `collect_start`・`collect_restart` は「終了処理中のため、収集を開始できません（この操作は実行されていません）」のエラー）。停止は断らない。終了処理（banto-hub の `RunningHub::shutdown` = Windows サービスの停止を含む、ChronoGazer の OS のシャットダウン・`banto-serve` の終了）に入った後の開始も同じく断る。終了処理の印は取り消せない別の印で、遅れて届いたトレイの「もう一度確かめる」でも解除されない。ChronoGazer では、終了処理の前に受け付けられて投入が遅れた開始も、終了の停止の後には走らない（収集のタスクが処理の直前に断る）。通常の運転中の REST の挙動は変わらない。
- **応答しない PLC が多いと「終了」に時間がかかり、終了の予算（5 秒）を超えて最終 flush と `collection_stopped` が残らないことがあったのを直した**（#588、2026-10-12。banto-hub と共通の収集エンジン `banto-collect` の修正）。収集の停止が接続を 1 本ずつ「止める合図 → 終わるのを待つ」していたため、応答しない接続 1 本ごとに読み取りの打ち切り（応答タイムアウト 1 秒）の残りを待っていた。全接続に先に合図を送ってからまとめて待つようにし、停止はおおむね接続 1 本分（応答タイムアウト以内）で終わる。最終 flush と `collection_stopped` が全接続の停止の後に 1 回、という順序は変えていない。「収集を停止」の操作・設定の変更で接続を外すときも同じ。
- **開発用の `banto-serve` の終了（Ctrl-C）を、デスクトップアプリと同じ順序にした**（#392 段階 B の B1-1、2026-10-12）。起動と終了の組み立てを `chronogazer_core::engine`（`EngineRuntime`）にまとめ、`banto-serve` をそれに乗り換えた（デスクトップアプリの乗り換えは次の B1-2）。終了は「収集の終了の印 → LAN の待ち受け → 収集の停止（最終 flush）→ Hub の購読の停止 → DB を閉じる」を 15 秒の予算で行う（前は Hub の購読の停止と DB を閉じる手順が無かった）。起動の失敗（Hub の初期化・ポートの使用中）は panic ではなく理由を出して終了コード 1 で終わり、ポートが使用中のときは収集を始める前に止まる。環境変数と既定値（`0.0.0.0`・`./banto-dev.sqlite3`・`BANTO_ALLOW_SETUP` など）は変えていない。
- **デスクトップアプリの起動と終了も `banto-serve` と同じエンジン（`EngineRuntime`）に乗り換えた**（#392 段階 B の B1-2、2026-10-12）。挙動は変えていない: 起動の順序（DB を開けてから窓を出す・LAN の自動起動・自動ログイン）、エラーの窓（既に起動中・旧形式の DB）、保存設定を読めないときに起動を止めること、トレイの「終了」と OS のサインアウト・シャットダウンの終了処理（5 秒の予算、失敗の知らせ）はそのまま。終了処理を 1 回に限る仕組みを banto-hub と共有の部品に寄せた。標準エラー出力に終了処理の結果の 1 行（「終了の後始末が完了しました（トレイの終了）」など）が出るようになった。
- **起動に失敗したときに落ちずに、エラーの窓で対処を選べるようにした**（#392、2026-10-12 オーナー決定）。時系列データの保存先（`data.dir`）を読めないときは「保存先のフォルダを選び直す」「既定の場所に戻して起動する」「終了」、DB が壊れている・開けないときは「バックアップから戻す」（今のリストアと同じ検査つき）「新しく作り直す」「終了」を選べ、選んだ後はそのまま起動を続ける。作り直す・戻すときも今の DB は `chronogazer.sqlite3.broken-<日時>` に名前を変えて残し（`-wal`・`-shm` も一緒に）、どの選択肢でも記録を消さない。作り直す・戻す・既定に戻すは確認を 1 回はさみ、対処が失敗したら同じ窓に理由を出す。新しい版の ChronoGazer が使った DB や、表に当てはまらない失敗は「終了」だけの窓で理由を出す（既に起動中・旧形式の DB の窓は今までどおり）。保存先のフォルダに書き込めないとき（USB の取り外し・権限・ドライブが無い）も、収集の開始を待たずに起動時に確かめて「書き込めない」の窓を出し、「もう一度確かめる」（差し直した後などに同じ保存先でやり直す）・選び直す・既定に戻す・終了を選べる。作り直す・戻すは、同じ DB を `banto-serve` などが使用中なら何も変えずに理由を出す（操作の前に起動の排他を取り、そのまま起動へ引き継ぐ）。バックアップから戻すは適用を確かめてから起動を続け、適用できなければ元の DB を元の名前に戻して理由を出す（空の DB で始めない）。選んだ対処は監査ログに `startup_recovery` として残る。あわせて、メインの窓はエンジンの起動が済んでから出すようにした。
- 内部の追加（見た目・挙動の変化なし。まだどのアプリからも使っていない）: 秘密（Hub の API キーなど）をファイルに保存する共有 crate `crates/banto-secret-store` を足した（#392 段階 B の B1-3、2026-10-13）。DPAPI の machine スコープ（`CRYPTPROTECT_LOCAL_MACHINE`）で守った blob を、1 アカウント 1 ファイル（名前は `sha256(account)`、中身はマジック `BSS1`・版数・アカウント・blob、entropy にアカウントを含める）で、継承しない保護された DACL（SYSTEM・Administrators がフル、指定したインストール利用者に「変更」、Users などには付けない）のディレクトリに置く。書き込みは一時ファイルからの原子的な置き換え。既にあるディレクトリの ACL が違えば読み書きせずに失敗する（自動では直さない）。`banto_hub_bootstrap::KeyStore` を実装し、サービス（B1-5）とデスクトップ（B2-4）が同じ Hub のキーを使えるようにするための部品。DPAPI の machine スコープは同じ PC の上でファイルを読めれば誰でも復号できるので、本当の境界は ACL（設計は docs/chronogazer/chronogazer-service-design.md §3.1(c)・§6）。
- 内部の追加（見た目・挙動の変化なし。まだどの host も使わない）: ChronoGazer のデータのルートの解決と配置 `chronogazer_core::paths`（`CHRONOGAZER_ROOT` → `%ProgramData%\ChronoGazer`）、host 種別 `Server`・`Service`、未認証の `GET /api/host`（`{product, hostKind, version, scope}` だけで、DB のパスは出さない。デスクトップの LAN サーバーや `banto-serve` にも `/api/auth/status` と同じ作法で出る）、`run\endpoint.json` の原子的な読み書き（古い・壊れたファイルは「無い」扱い）を足した（#392 段階 B の B1-4、2026-10-13）。サービスのシェルが「このポートで動いているのは自分の DB のエンジンか」を見分けるための部品（設計は docs/chronogazer/chronogazer-service-design.md §3.1(b)）。
- **終了の直後に、DB のファイルがまだ使われていることがあったのを直した**（2026-10-13）。終了処理で保持期間の掃除（#538）を途中で落としていたため、設定を読むために開きかけていた DB の接続が終了処理の外に残り、終了が返った後（最大 1 秒弱）に DB を閉じて書き戻していた（終了直後に DB をコピー・移動・置き換えると、古い内容が書き戻されうる）。掃除は途中で落とさず、止める合図を送って終わるのを待ってから DB を閉じるようにした（掃除の途中なら、終了がその分だけ延びうる。終了が時間切れになっても掃除の終わりは追い続け、もう一度終了を呼べば掃除を待つ。掃除が終わるまでは DB の排他も返さない）。監査の保留の定期の流し込みは今までどおり途中で止める（banto 側の対応待ち）。
- **画面の無い本番用の ChronoGazer の記録エンジン `chronogazer-server`（コンソール版）を足した**（#392 段階 B の B1-5、2026-10-13）。`chronogazer-server.exe` を引数なしで起動すると、`%ProgramData%\ChronoGazer`（`CHRONOGAZER_ROOT` で上書き。絶対パスだけ）のデータで収集し、`127.0.0.1:<server.port>`（既定 8721）で画面と REST を出す（LAN は設定 `server.*` がデスクトップと同じ条件を満たすときだけ足す。最初の管理者は `127.0.0.1` の待ち受け（この PC）からだけ作れ、LAN の待ち受けでは作れない。`0.0.0.0` で 1 本にまとめたときは、この PC からも作れない）。Hub の API キーは DPAPI で守ったファイル（`secrets\hub-keys`）に置くので、再起動しても Hub の購読を張り直す。ログは `logs\chronogazer-server-YYYY-MM-DD.log`（コンソールにも出す。30 日より古いものは消す。設定 `log.retention_days`）。Ctrl-C、またはコンソールのウィンドウを閉じたときは、通常は最終の書き出しと `collection_stopped` を残してから終わる（既知の例外: Ctrl-C の後始末が 4 秒を超えている最中にウィンドウを閉じると、OS の猶予（約 5 秒）のため最終の書き出しが切れうる。起動の直後（PLC に接続中）に閉じると、行は失わないが `collection_stopped` が残らないことがある）。起動できないときは理由と手で行う対処を出して終了コード（同じデータを使用中 = 2、その他 = 3）で終わる。デスクトップ版の `%APPDATA%` のデータは読まない。Windows サービスとして動かすのは B3。あわせて、終了の後始末の 1 回化（`ExitCleanupOnce`）を Tauri に依存しない `crates/banto-exit-once` に分けた（`banto-desktop-tray` は再公開。挙動は不変）。
- **`chronogazer-server` に、この PC からログインせずに入る口（grant `localDesktop`）と、LAN の公開設定・認証の設定の REST を足した**（#392 段階 B の B2-1、2026-10-14）。要求の送り元と `Host` の両方がこの PC（`127.0.0.1`・`localhost`・`[::1]`）のときだけ `POST /api/auth/grant/localDesktop` がセッションを出す（要求ごとに判断するので `0.0.0.0` で 1 本にまとめた待ち受けでも LAN からの要求には出さない。LAN 専用の待ち受け・デスクトップ版・`banto-serve` では出さない）。最初の管理者を作るまでの間は管理者、その後は設定 `auth.local_grant`（`off`・`viewer`・`editor`・`admin`、既定 `off`）の権限で、権限を変えたときは発行済みのセッションをすぐ切り、新しい権限で入れるのは次の起動から。監査ログに `login`（`via: localGrant`、操作者 `localDesktop`）が残る。最初の管理者の作成（`/api/auth/setup`）も同じく要求ごとの判断にした（外のページからの DNS rebinding で作られない。B1-5 では `0.0.0.0` にまとめるとこの PC からも作れなかったが、作れるようになった）。管理者向けの `GET`/`PUT /api/settings/server`（LAN の公開設定。`PUT` はこの PC からだけで、LAN の待ち受けをその場で開け閉めする。ポートの変更と `0.0.0.0` は次の起動から）と `GET`/`PUT /api/settings/auth`（`localGrant`。`PUT` はこの PC からだけ。ログイン不要モードは REST では読むだけ）を足した。デスクトップ版の「LAN 設定の保存して適用」は同じ処理を使うようにした（挙動は不変）。画面の対応は B2-2。

### 変更（banto-hub）

- **デスクトップ版（`banto-hub-shell.exe`）が、OS のサインアウト・シャットダウンでも収集を止めて最終 flush してから終わるようにした**（#586、2026-10-12）。これまでは OS の終了のときに `RunningHub::shutdown`（収集の停止・最終 flush・セッションの切断）を通らずに落ちていた（トレイの「アプリを終了」だけが通していた）。トレイの「アプリを終了」と OS の終了の後始末は共有で、プロセスで 1 回だけ走り、後から来た方は先に始まった後始末の完了を待つ。待つ上限はトレイの終了 15 秒・OS の終了 5 秒で、超えたら待たずに終了し、正常に終わったときとは別の文言でログに残す（本体の結果のログは、実際に後始末を走らせた経路のワーカーが**結果を公開する前に**1 回だけ出すので、先に結果を受け取った経路が即戻ってプロセスが終わっても診断は失われない。結果を受け取っただけの経路は出さない。待ちの打ち切りは各呼び出しが自分で出し、先行が打ち切られた後に来た経路は自分の上限を名乗らない）（OS の終了ではダイアログを出さない）。**トレイの「アプリを終了」にも上限が付いた**（これまでは停止が終わるまで無期限に待っていた）。ホストの切替（サービスへ・アプリへ）の途中で終了したときは、切替が止めている・起動している Hub の完了も同じ上限で待ち、終了の後は切替・「再試行」で新しい Hub を起動しない。終了が始まった時点でまだサービスを操作していない切替は、サービスを操作せずに取りやめ、操作を始めた切替は最後まで進めて終了がその完了を待つ（同じ上限まで）。アプリへの切替（サービスの停止）の途中で終了すると、サービスは止まったままアプリも終わる（終了がサービスを開始し直すことはしない）。サービスへ接続しているとき・fallback 画面のときの終了は、従来どおりサービスを止めない。
- **応答しない PLC が多いと、収集の停止が接続の本数に比例して長くなり、デスクトップ版の終了の上限（OS の終了 5 秒・トレイ 15 秒）に収まらなかったのを直した**（#588、2026-10-12。収集エンジン `banto-collect` の修正で ChronoGazer にも効く）。停止が接続を 1 本ずつ止めて待っていたため、応答しない接続 1 本ごとに約 0.2〜0.4 秒かかっていた（#587 の実機確認で 20 本 4.7 秒・40 本で OS の終了の 5 秒を超過・80 本 12.4 秒・130 本でトレイの 15 秒を超過）。全接続に先に止める合図を送ってからまとめて待つようにした（ローカルの計測で 20・40・80・130 本とも約 1 秒以内。直列のままだと同じ計測で 4.2・7.5・11.8・17.4 秒）。最終 flush（単一の書き手）と `collection_stopped` は全接続の停止の後に 1 回、シミュレータの停止は接続の停止の後、という順序は変えていない。1 本の接続のタスクが異常終了しても他の停止と最終 flush は妨げない（従来どおり）。「収集を停止」の操作・稼働中の構成変更で接続を外す・置き換えるときも同じ経路で速くなる。版は上げていない。
- 内部の整理（見た目・挙動の変化なし）: `profile_lock.rs` の排他の仕組み（Windows の名前付き mutex `Global\BantoHub.<profile-id>`・`profile.lock`・非 Windows の `flock`）を共有 crate `crates/banto-instance-lock` に移し、banto-hub 側は profile-id・ディレクトリ作成・エラーの包みだけを持つ薄いラッパーにした（#392 A1。ChronoGazer が同じ仕組みを使うため。mutex 名・`profile.lock` の場所と JSON は従来のまま）。
- 内部の整理（見た目・挙動の変化なし）: デスクトップシェルの窓の前面化・× でトレイへ格納・初回の通知（既読の印 `tray-hint-shown` の場所と文言は従来のまま）・「アプリを終了」の確認ダイアログの呼び出しを、ChronoGazer と共有の crate `crates/banto-desktop-tray` に移した（#392 A2。ChronoGazer もトレイ常駐になったため）。
- **banto-hub は Hub 経由の接続（`protocol: "hub"`）を作らない**（#383 段階3 の P2）。共有の `banto-tags` が `hub` を受け付けるようになったが（上の ChronoGazer の節、migration 0019 は banto-hub の DB にも起動時に当たる）、Hub が自分自身を購読することは無いので、REST の `POST`/`PUT /api/plc-connections`、MCP の `create_connection`/`update_connection`、未適用キューの適用のすべてで `protocol` の項目エラー（422・MCP は `isError`）にする。収集中・ロックダウン済みでもキューへ積む前に断る。接続フォームの選択肢・MCP の入力スキーマの `protocol` の列挙には `hub` を足していない。
- デスクトップシェル（`banto-hub-shell.exe`）の中の Hub が、既定の 8722 が使用中のとき OS 割り当てのポートで起動するようにした（#479、2026-10-10 オーナー決定）。これまでは 8722 をシェル以外のプロセス（別のアプリ、別の profile で動かしている Hub 本体など）が使っていると起動に失敗していた（シェルは単一インスタンスなので、シェル同士はぶつからない。profile ごとにシェルを同時に起動することはできない）。退避するのは `PORT` 環境変数を指定しておらず、設定 `server.port` も既定のままのときだけで、窓は実際のポートへ移る。退避したときは標準エラーに警告を 1 行出し、この Hub には 8722 を前提にした外のクライアント（Sink など）はつなげない。サービス版・コンソール版の Hub、`BANTO_BIND`、gRPC のポート、外向けの既定（8722）は変えていない。詳細は docs/hub/banto-hub-operations.md §2。
- **しきい値を banto-hub から外した（#533、2026-10-08 オーナー決定「しきい値は使う側（記録計・SCADA）が持つ設定で、Hub は持たず警報を判定しない」）。動作の変更**:
  - banto-hub は**しきい値を判定せず、しきい値のイベント（`threshold_entered` / `threshold_cleared`）を出さない**。収集の組み立て（`banto_collect::build_config_from`）がどのタグにもしきい値を持たせない。`/api/v1/events` などに出るのは収集開始/停止・PLC 断/復旧などだけになる（過去に記録したしきい値のイベントの行はそのまま残る）。
  - 共有のタグ定義 `banto-tags` の `tags` からしきい値の列（`threshold_h` / `threshold_hh` / `threshold_l` / `threshold_ll`）を外した（migration 0018。表の作り直しで、残りの列の値・制約・索引・採番位置は保つ）。**起動時に自動で当たり、列の値は捨てる**（移す先は無い。必要なら記録計・SCADA の側で設定し直す）。ChronoGazer の DB にも当たる（ChronoGazer は #532 から列を使っていない）。
  - タグの画面（単票・連続登録）からしきい値の欄を外した。REST（`POST`/`PUT /api/tags`・`/api/tags/batch`・`/api/tags/batch-update`）と MCP（`create_tag` / `update_tag`）は、しきい値を**値付きで**送ると黙って捨てずに `thresholdH` などの検証エラーで断る（`null` は通る。一括は従来どおり `200` + `ok: false` の行ごとのエラー）。MCP の入力スキーマ・`update_tag` の必須項目からも外した。タグの応答（`GET /api/tags` など）にしきい値の項目は無くなった。
  - CSV の列から `thresholdH`〜`thresholdLl` を外した（18 列）。#533 より前の CSV はヘッダが合わず取り込めないので、4 列を消してから取り込む。
  - **設定パッケージ（JSON）の形を変えた**: export はしきい値を書かない。取り込みは、しきい値が `null` か項目の無いタグは通し、値の入ったしきい値を持つタグがあれば取り込みを断る。版（`schemaVersion`）は 1 のまま（しきい値を使っていない旧パッケージはそのまま取り込める）。
- 共有の `banto-collect` の変更（ChronoGazer の #532）に伴い、banto-hub の `collect_events` にも列 `limit_value`（しきい値のイベントの判定に使ったしきい値）が起動時に足された。banto-hub は #533 でしきい値を判定しなくなったので、この列に値が入るのは ChronoGazer だけ（REST の `/api/v1/events` の応答・gRPC・ストリームの形は変えていない）。
- ChronoGazer の組み込みサーバー（デスクトップ版の LAN アクセスと `banto-serve`）と banto-hub のサーバー（コンソール/サービス/デスクトップ版の共通経路）の応答に、banto のセキュリティヘッダー（`with_security_headers`: CSP・`nosniff`・`X-Frame-Options: DENY`・`Referrer-Policy: same-origin`）を付けた（#500）。admin-template と同じく Router の最外に掛ける。
- デスクトップ版（`banto-hub-shell`）の窓に CSP を設定した（#505。ChronoGazer と同じ値）。この CSP が掛かるのは起動中・起動失敗のプレースホルダ（`ui/index.html`）だけで、navigate した後の管理画面には Hub の応答の CSP（#500）が掛かる。その応答の CSP は `connect-src 'self'` なので、デスクトップ版で `/status` を読み込む（起動直後・再読み込み）たびに、サービス状態を取る IPC（`host_switch_status`・`sink_service_status`）の最初の fetch がコンソールに CSP 違反を出し、Tauri が postMessage に切り替えて表示は出ていた。→ 下の banto v5.0.0 追従で解消した。
- **#505 の残り（`/status` の CSP 違反）を解消した。** Hub の応答の CSP を banto の `with_security_headers_using` に替え、**TCP の接続元と要求の宛先（`Host`）の両方が loopback の要求にだけ** `connect-src` に Tauri IPC（`ipc: http://ipc.localhost`）を足す（banto v5.1.0 の `request_is_loopback_local`）。LAN から直接つなぐブラウザ・接続元の分からない要求・`Host` が loopback でない要求は厳格なまま。広げた CSP を普通のブラウザが受け取っても、`ipc:` は扱えない scheme で、`http://ipc.localhost` は閲覧者自身の loopback の 80/443 番を指すだけ。v5.0.0 の接続元だけの判定（`request_from_loopback_peer`）では、同一ホストのリバースプロキシ（Caddy など）の後ろで LAN の閲覧者にも広げた CSP が届いていたので、v5.1.0 で宛先との AND に絞った（2026-10-06 オーナー決定）。**運用条件: プロキシは受け取った `Host` を保つ（Caddy の既定のまま。nginx は `proxy_set_header Host $host`）。共有キャッシュを前段に置かないか、`Host` ごとに分ける**（banto-hub-operations.md §6）。デスクトップ版の `/status` で違反 0 件・サービス状態の表示を実機で確認した。
- 監査ログ画面を banto v5.0.0 の `SnapshotListResource` の API に寄せた（ChronoGazer と同じ。#511 の回避策の撤去）。banto-hub だけが使っていた `runWithLimit.ts` を削除した。
- **DB に書けない・応答しないときの監査を失わないようにした（#437）。** banto v6.5.0 の監査の保留（banto ADR-0019）を配線し、`record` を通る監査（REST・MCP・gRPC。書き込み受付の無効化・有効化を含む）は、書き込みを 3 秒で打ち切ってデータディレクトリの `audit-spool/` に 1 件 1 ファイルで保留し、起動時・次の書き込みの成功時・30 秒ごとに `audit_log` へ流し込む（保留ごとの `pending_id` で 1 件だけ。流し込んだ行は `detail.spooled = true`）。DB が固まっているときの REST の無効化の応答は最長およそ 13 秒（照合 5 + DB 保存 5 + 監査 3）に収まる。保留の件数・最も古い時刻・捨てた件数を `GET /api/v1/status`（`audit_pending_count`・`audit_pending_oldest_ts`・`audit_dropped_count`・`audit_failed_count`、`/api/status` は camelCase）と状態画面の「書き込み受付」の「監査の保留」に出す。運用ガイド §4 の「監査は標準エラー出力への best-effort」を置き換え、§9 に保留の場所・上限（10,000 件）・保持期間・保護を書いた。
- **監査の記録失敗と保留の警告行が `banto-hub-service.log` に出るようにした。** banto v6.6.0 の `AuditLogService::with_log_sink` を `audit_spool::build_audit_service` で `hub_log::log_err_line`（標準エラー + サービスログファイルへのミラー）に向けた（保留が付かなかったときの組み立てにも付ける）。標準エラーの無い Windows サービスでは、これまで保留・流し込みの警告と記録失敗の行がどこにも届かなかった。昇格プロセスの `AuditLogService` は `try_record`（失敗を `Err` で返す）しか使わないので付けない。`docs/hub/banto-hub-operations.md` §9 を更新した（保留の溜まり具合は引き続き状態画面が第一の手段）。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.6.0` から `v6.7.0` に上げた（追加のみ。`@banto/ui` に `Modal`・`Drawer` と重ね順のヘルパー（`layering.ts`: `hasVisibleLayerAbove` / `hasVisibleMenuLayer` / `attachFocusTrap` / `restoreFocus` など）を追加。`LAYER_ABOVE_SELECTOR` は `LAYER_SELECTOR`、`DrawerCloseSource` は `OverlayCloseSource` に改名）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.7.0（タグ v6.7.0 = `1ffe507`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.5.0` から `v6.6.0` に上げた（追加のみ。`AuditLogService` に `with_log_sink` / `with_shared_log_sink` を追加。監査の記録失敗と保留の警告行を `eprintln!` ではなく差し込んだ出口へ流せる。何も付けなければ従来どおり）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.6.0（タグ v6.6.0 = `4da9930`）であることを確認した。
- **書き込み受付の無効化（REST・MCP）が、DB を待って固まっている有効化の後ろで応答を待ち続けないようにした。** これまでは、有効化が DB の応答を（制限なしで）待っている間に無効化が来ると、受付は即座に止まるものの、無効化の応答は有効化の完了まで返らなかった。無効化は有効化に知らせて待つのをやめさせ（有効化は 409 `write_control_stop_interrupted`）、有効化の DB 書き込みは取り消さずに、無効化の DB 書き込みを**必ずその後に**行う（DB に最後に残るのは無効）。状態ファイルは「再開の途中」のまま（「有効」は書かない。再起動は無効で起動）。有効化が前の無効化の遅れた DB 書き込みを待っている間に来た無効化も同じで、待っていた書き込みは次の有効化に引き継ぐ。有効化の DB が固まっているときの無効化は、無効化自身の DB 保存の上限（5 秒、打ち切った有効化の書き込みの完了待ちを含む）で `dbTimedOut` として返るので、REST の無効化の応答は有効化と重なっても最長およそ 13 秒（照合 5 + DB 保存 5 + 監査 3）に収まる。有効化そのものには引き続き制限時間を付けない（打ち切った「有効」が後から DB に残るのを避けるため）。無効化が受付を止めてから保存の順番を待っている間に届いた有効化は、何も保存せずに 409 にする（その有効化が先に保存を始めて DB で固まると、無効化の応答が上限を超えて待たされたため）。REST・MCP の無効化・有効化は別タスクで最後まで走らせ、クライアントが切断しても途中で止めない（有効化の確定の途中で切断され、続く無効化の後に遅れた「有効」が状態ファイルに置き換わる・順番を待つ間に切断された無効化が保存されない、を防ぐ）。監査（成功・失敗とも。#431 の `sessionCheck` の印・actor・`origin`・`result` は従来どおり）と変更の通知も同じ別タスクの中で書くので、切断した要求の監査も 1 件だけ残る（#437 の監査の保留を通る）。どこにも保存できなかった無効化の説明（「再起動すると最後に保存した状態に戻ります」）を、保存されていた内容で起動が決まる正確な表現に直した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.4.0` から `v6.5.0` に上げた（追加のみ。`@banto/charts` の `LineChart` に `formatTooltip` を追加（まだ使っていない）、`banto-admin-services` の `AuditLogService` に任意の監査の保留（`with_spool`、banto ADR-0019、#437）を追加。保留を付けなければ従来どおり）。監査の保留が使う `audit_log.pending_id` のマイグレーション `0008_audit_log_pending_id.sql` を、両アプリの `migrations-sqlite/` に上流と byte 等価でコピーした（ChronoGazer はまだ保留を有効にしないが、同じ集合に揃える）。`0101` 以降を適用済みの既存 DB でも、次の起動で `0008` が流れることをテストで確かめた（sqlx 0.9 は番号の逆転を拒まない）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`banto-admin-services` の依存に `uuid` が 1 行増えた。`uuid` 自体は既に lock にあり版は変わらない。`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.5.0（タグ v6.5.0 = `c8b5d34`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.3.1` から `v6.4.0` に上げた（v6.3.2: 折れ線系チャートの左の余白が目盛の幅に合わせて広がる、v6.4.0: `@banto/charts` の `LineChart` に `includeY` を追加。いずれも後方互換）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.4.0（タグ v6.4.0 = `d972480`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.3.0` から `v6.3.1` に上げた（patch。公開 API の変更なし。`banto_server::static_files::static_router` が、どのルートにも合わない `/api` と `/api/...` に SPA の `index.html`（200）ではなく JSON の 404（`kind: not_found`）を返すようになった。ChronoGazer・banto-hub 共通で、存在しない API の呼び出しが HTML の 200 になる問題 #547 を解消）。両アプリに、本番と同じ合成のルーター越しの回帰テストを足した（存在しない `/api/*` は 404 JSON・既知のルートと SPA のルートは従来どおり）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.3.1（タグ v6.3.1 = `8841504`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.2.0` から `v6.3.0` に上げた（追加のみ・後方互換。`@banto/charts` の `Gauge` が `value: null`（「—」を出す）と下側しきい値 `warningLow` / `dangerLow` を受けるようになった。`LineChart` の欠測の分割・帯のクリップも入るが、両アプリともまだ使っていない。banto-hub の挙動は変えていない）。`Cargo.lock` は banto の 4 crate の行だけを書き換え（`cargo metadata --locked` が通ることを確認）、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.3.0（タグ v6.3.0 = `be031a4`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v6.0.0` から `v6.2.0` に上げ（追加のみ）、`@banto/ui` を足した（両アプリ。`vite.config.ts` の `optimizeDeps.exclude` にも）。`Cargo.lock` は banto の 4 crate の行だけ、`pnpm-lock.yaml` は `@banto/*` の項目を消して再生成し、`version:` が 6.2.0（タグ v6.2.0 = `021c71e`）であることを確認した。
- トースト（ストアと `ToastHost`）とコマンドパレットの表示部を `@banto/ui` に寄せた（banto #220 段階 3。ChronoGazer と同じ）。取り消しトースト（タグ削除）は id が文字列・アクションが `onAction` になっただけで挙動は同じ。パレットは #381 の層の約束を banto 側へ移したものを使い、`escLayering.ts`・`focusTrap.ts`・`focusRestore.ts` は Drawer/Modal などのために残す。見える違い: トーストの読み上げ領域が 2 つ（`role="alert"`・`role="status"`）になり種類ごとに背景が色付き、パレットの選択行の色が `--banto-surface-hover` になった。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v5.1.0` から `v6.0.0` に上げた（major。`WindowedListResource` の `error`・`failedBlocks` の削除と、`SnapshotListError`・`isSnapshotListError`・`SnapshotListFailureCode`・`SnapshotListErrorFailure` の `ListBlockError` 系への改名。banto-industrial は `WindowedListResource` を使っておらず、影響はテスト 3 ファイルの `isSnapshotListError` → `isListBlockError` だけ。挙動は変えていない）。`Cargo.lock` は banto の 4 crate の行だけ、`pnpm-lock.yaml` は `@banto/*` の項目を消して `pnpm install --no-frozen-lockfile` で再生成し、`version:` が 6.0.0（タグ v6.0.0 = `bb4bd76`）であることを確認した。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v4.0.0` から `v5.1.0` に上げた（v5.0.0 を経由。v5.1.0 は `request_is_loopback_local` の追加のみ）。`Cargo.lock` は banto の 4 crate だけ（`cargo update -p` が無関係な `windows-sys`・`socket2`・`heck` の参照を入れ替えたので、banto の行だけに戻した）と、デスクトップ版のテスト専用の依存の整理（`axum`・`tower`・`tokio` を外した）、`pnpm-lock.yaml` は `@banto/*` のみ。
- 監査ログ画面のブロック読み込みを banto の `SnapshotListResource` に寄せ、画面を admin-template の形にした（banto #248。自前の `auditBlocks.ts`・`blockCache.ts` を削除）。剪定の `deletionEpoch` でも失効を見る、「再読み込み」は処理中でも押せる、選択中の行を強調する。REST の wire は変わらない。
- users/settings/audit のサービスと、auth（status/setup/change-password）・users・audit-log の REST の口を banto v3.0.0 のものに置き換えた（#502、I3'）。banto v2.1.0 の #277（初回セットアップの原子化）・#278（失敗ログインの名前の切り詰め、無効なログアウトを記録しない）が入る。保持設定の変更の監査は `settings_change` / `settings` になった。#431 の認証ゲートと RBAC の床、hub 固有の設定キー・各ルーターは自前のまま。
- 管理 UI を SvelteKit 3（`@sveltejs/kit` 3・`@sveltejs/adapter-static` 4）と TypeScript 6 に移行し、npm の `@banto/*` を banto v4.0.0 に上げた（ChronoGazer と同じ banto #325 の経路 B: `svelte.config.js` を廃止して `vite.config.ts` に、`$lib` → `#lib`、ナビ・設定カテゴリの表の `AppPath` とアプリ内の遷移先 `goto()`・`redirect()`・`href` の `resolveAppPath()` 経由、`invalidateAll()` → `refreshAll()`、`error(status, message)`。あわせて #326 の `navigationSettled.svelte.ts` を写し、ナビゲーションの途中で配線①の再 load を始めない）。画面の URL・挙動は変わらない。これで両アプリの Rust・npm が banto v4.0.0 に揃った。
- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v3.0.0` から `v3.0.1` に上げた。`Cargo.lock` は banto の 4 crate と workspace の版だけ、`pnpm-lock.yaml` は `@banto/*` のみ。
- デスクトップ版（`banto-hub-shell`）で Hub の起動に失敗したとき、フォールバックの画面が「起動中…」のまま変わらないことがあったのを直した（#514）。起動判定の文言の書き込み（`eval`）がプレースホルダの読み込みより先に走ると捨てられていた（実機の計測で `readyState` が `loading`・要素なしを確認）。文言をシェルが持ち、ページの読み込みが終わるたびに書き直し、読み込み中なら `DOMContentLoaded` を待つ。ポートを塞いだ実機確認で、修正前は 20 回中 10 回「起動中…」のまま、修正後は 20 回中 20 回とも文言が出た（再読み込みしても残る）。
- 設定の書き込み（PLC接続・収集グループ・タグの作成・更新・削除、一括、保留した変更の適用。REST と MCP）が、別の書き込みと重なったとき `database is locked`（REST 500）で失敗しうるのを直した（#528）。これらは検証の `SELECT` の後に書き込むが、トランザクションを素の `BEGIN`（DEFERRED）で始めていたため、その間に別の接続が書き込みを確定すると、WAL では待たずに `SQLITE_BUSY_SNAPSHOT` になっていた。`BEGIN IMMEDIATE` で始めるようにし、書き込みロックが空くまで待つ。本物の版の食い違いは従来どおり `409`。ChronoGazer の同じ修正は #527。
- 書き込み（flush）が失敗しても、その回に溜めていた行を失わないようにした（#538。banto-tstore の修正で、ChronoGazer と banto-hub の両方に効く）。失敗した行はバッファに残り、次の flush でもう一度書く。失敗が続いてバッファが上限（既定 8,000,000 セル）を超えたときは`ptime` の古い行から（時計の巻き戻しで単調でなくても）捨て、件数を数えてログに出す（`TsWriter::dropped_rows`）。また、列が多いグループで複数行 INSERT が SQLite の 1 文のバインド数の上限（32,766）を超えて失敗しないよう、行数を区切って書くようにした。banto-hub の配布物にも入るが、バージョンの引き上げは次回の公開時に行う。
- 日付の切り替えの書き込み（flush）が失敗し続けている間に来た新しい日付の行を、受け付けずに失うことがなくなった（#542。banto-tstore の修正で、ChronoGazer と banto-hub の両方に効く）。以前は前の日付の行だけがバッファに残り（#538）、新しい日付の行は書き込みのエラーで返されてどこにも残らず、`TsWriter::dropped_rows` にも数えられなかった。今は新しい日付の行も日付ごとに分けてバッファに溜め、前の日付が書けた時点で日付ごとにそのファイルへ切り替えながら元の順に書く。失敗の間も書き込みのエラーは返し続けるので、収集側の書き込み失敗のログとイベント（失敗の開始・復旧）はこれまでどおり出る。バッファの上限（既定 8,000,000 セル）は全日付の合計で、超えたら全日付を通して `ptime` の古い行から捨てて数える。保持期間の削除（`TsWriter::prune_files` / `plan_prune`）は、未書き込みの行がある日付のファイルをすべて残す。終了時（`close`）の最後の書き込みも失敗したときは、書けなかった行を `dropped_rows` の件数に足してログに出す。banto-hub の配布物にも入るが、バージョンの引き上げは次回の公開時に行う。
- 保持期間を過ぎたデータファイルの削除（起動時と 24 時間ごとの定期、`POST /api/store-settings/prune-now`）を、収集中は書き込み側（`TsWriter::prune_files`）を通して行うようにした（#541。ChronoGazer の #540 と同じ形）。書き込みの失敗でファイルの切り替えができず古い日付のまま開いているファイルを、保持日数を過ぎていても消さない（以前はファイル名の日付だけで消し、溜めた行の書き先を失いえた）。収集が止まっているときはこれまでどおり。削除は収集の停止と直列にし（書き手の参照を残して停止の接続プールの close を妨げない）、設定の反映で書き手が入れ替わっても、削除のたびに今の書き手を読み直す。設定画面の削除予定数（`prune-preview`）も同じ書き手の判定で数え、実際に消える件数とずれない。定期の剪定で保持設定が読めなかったときは、既定の日数で消さずにその周期をスキップして次の周期で再試行する（無制限・長い保持の設定の履歴を、読み取り失敗で失わない）。

## v0.2.0-alpha.28 — 2026-10-04（アルファ）

banto v3.0.0（2026-10-04、ADR-0017「資格情報なしのセッション発行は grant に一本化」、破壊的変更）に追従した（Rust の `banto-*` と npm の `@banto/*` を同じタグに。経路 A と、コピーしていた `extra_auth_router`・保護レイアウトの経路 B をセットで書き換えた）。**試運転モードを「認証を迂回する」仕組みから「試運転中だけ資格情報なしで発行される合成 admin の grant セッション」に切り替えた**（オーナー決定 2026-10-02〜04）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。DB の移行は無い（既存の DB は壊してよい、アルファ）。

### 上げる方への注意: 旧形式の DB は起動を拒否する（#485、2026-10-02）

- **alpha.27 以前の DB では起動しない。** DB スキーマを banto の admin-template と同じ形（`sqlx::migrate!`、記録テーブルはアプリごとに `_sqlx_migrations_banto_hub` / `_sqlx_migrations_banto_tags`）に整理した。自動の移行は無く（アルファのため既存の DB は壊してよい、オーナー決定）、古い DB を開くと何も書き込まずに起動を拒否し、「この DB は旧形式です。<DB のパス> を削除または退避して起動し直してください」とログ（サービスならログファイル、デスクトップ版なら起動エラー画面）に出す。
- 上げる手順: Hub（サービス・デスクトップ版）を止める → プロファイルの DB（既定は `C:\ProgramData\BantoHub\profiles\default\config\banto-hub.sqlite3` と `-wal`・`-shm`）を退避または削除 → インストーラで上げる → 起動すると新しい DB が試運転モードで作られる。接続・グループ・タグ・ユーザー・API キーは作り直しになる。手順は運用ガイド §1「旧形式の DB で起動を拒否されたとき」。
- インストール版は初回セットアップ（`/login` の作成画面）を許可していない。試運転中に「ユーザー管理」から admin を作ってからロックダウンする。

### 外から見える変化（試運転モード）

- **試運転中（未ロックダウン）でも、管理 REST・管理 WS（`/api/tag-stream`）はすべて bearer が必須になった。** トークン無しで管理 REST を叩いていた外部ツールは、先に `POST /api/auth/grant/commissioning`（`X-Banto-Client` ヘッダ、本文なし）で試運転の grant を取り、その `token` を `Authorization: Bearer` で付ける。応答は `{ success: true, token }`。
- grant の条件は **未ロックダウン かつ 接続元が loopback**。LAN からの要求・接続元が分からない要求は 403。`GET /api/auth/status` が `grants: { commissioning: bool }` を返す（同じ判定）。同時に有効なトークンは 16 本まで、寿命は通常のセッションと同じ（8h / idle 1h）。
- `GET /api/auth/identity` は grant のセッションを `{ id: "commissioning", name: "試運転モード", role: "admin", kind: "commissioning" }` で返す（アカウントは `kind: "account"`）。監査の actor は従来どおり `commissioning`。
- **ロックダウン（`POST /api/commissioning/lock-down`、MCP の `lock_down`）は、フラグの保存の直後に試運転の grant のトークンをすべて失効させる。** 以後そのトークンは 401、`GET /api/auth/identity` は `200 null`、開いていたストリームは次の再検証（15 秒以内）で `1008` / `session_revoked` で閉じる。監査の `detail` に `revokedGrants: n`。ロックダウンの操作自体に試運転中は grant のトークンが要る（アカウントの admin でも可）。
- WebSocket の close の理由文 `commissioning_ended`（#440）は無くなった（試運転の grant も `session_revoked`）。
- 試運転中のログアウトはトークンを捨てるだけで、次に保護画面を開くと画面が grant を黙って取り直す（試運転はロックダウンでしか終わらない。2026-10-02 のオーナー決定どおり）。アカウントでログインしているときは試運転中でもそのアカウントの権限で動く。設定画面の「セキュリティ」カテゴリ（ロックダウン）は、セッションの種別ではなく**サーバーが試運転中か**（`GET /api/commissioning/status`）で出し分けるので、初回セットアップで作った admin アカウントでログインしたままでもロックダウンできる（本人のトークンは残り「ログイン中のアカウントで続けます」。試運転の grant で操作していた場合はログイン画面へ）。
- 試運転の grant セッションでもユーザーを削除できる（自己削除ガードの行 id 照合だけが外れる。admin 限定と「最後の admin は消せない」はそのまま）。
- ユーザー削除以外の管理 REST の wire・設定・DB は変わらない。`/api/v1/*`（API キー）・MCP・gRPC は従来どおり試運転モードの対象外。

### Banto アプリの自動発行（`crates/banto-hub-bootstrap`、#332）

- 自己発行は「`GET /api/commissioning/status` → `POST /api/auth/grant/commissioning` → grant の bearer で `POST /api/api-keys`（旧キーの失効も同じ bearer）→ `POST /api/auth/logout`」の 4 手順になった。grant の 403/404 は `NeedsPairing`。grant は発行が終わったら成否に関わらず logout する。

### 運用条件（リバースプロキシ配下、ADR-0017 §6）

- 同一ホストのリバースプロキシの後ろでは外部の要求も loopback に見えるため、grant の loopback 判定は守りにならない。**外部公開の前にロックダウンする／再試運転の間も `/api/auth/grant/{kind}` をプロキシから外へ出さない**の 2 点を運用ガイド §6・§19 に書いた（技術的には防げない、運用に委ねる判断）。

### 変更（内部）

- banto の依存（`banto-core` / `banto-storage` / `banto-server` / `banto-admin-services`、`@banto/*`）を `v2.1.1` から `v3.0.0` に上げた。`Cargo.lock` は banto の 4 crate と workspace の版だけ、`pnpm-lock.yaml` は `@banto/*` のみ。
- `apps/banto-hub/core/src/rest.rs`: `require_auth_or_commissioning` を `require_session` に改名し、未ロックダウン中の無認証の素通し・要求ごとの合成 identity・`RoleGuard` の試運転分岐・`acting_user` の合成を削除した。残したもの（#431）: `OperationKind::StopWrites`、`SessionCheck` の `Unverified`/`Revoked`、`session_gate_decision`、`STOP_SESSION_CHECK_TIMEOUT`、`UnverifiedStopException`、`/api/write-control/disable` だけへの適用。`extract_ws_protocol_token` と `SessionStreamCredential` も残し、grant のトークンを同じ `AuthState` の検証に接続した。`CommissioningStreamCredential` と `RevokedReason::CommissioningEnded` は削除。
- `apps/banto-hub/core/src/commissioning.rs`: `commissioning_grant_spec`（kind `commissioning`、合成 admin 固定、条件 = 未ロックダウン、`require_loopback_peer: true`、`max_sessions` 16）。`CommissioningService::load` が `AuthState` を受け取り、`lock_down` が保存の直後に `revoke_grant_tokens` を呼んで件数を返す。
- 管理 UI: `commissioningPolicy.ts`（policy runner、`adopt`/`end`）を削除し、`(app)/+layout.ts` は `grantFallback(..., { kind: 'commissioning' })`。`commissioningLockDown.ts` は「lock-down → 確認が `none` → /login」。`hubLogout.ts` は `logoutAndLeave` に委ねる。`tagMonitorAdmin.ts` のトークン無しの WS 分岐を削除。
- ChronoGazer: コピーしていた `extra_auth_router` に空の `GrantRegistry` と `grant_router` を merge し、`GET /api/auth/status` は `{ initialized, grants: {} }`。`UsersService::delete_user` の acting id を `Option<i64>` に（grant セッションの分岐は banto v3.0.0 と同じ形。ChronoGazer に grant は無い）。閲覧公開は使わない。
- テスト（ADR-0017 の必須項目）: 競合の統合テスト `an_issuance_parked_before_the_insert_loses_to_a_lock_down_that_completed_meanwhile`（`rest.rs`）、`tests/stream.rs` のブラウザ相当（`Sec-WebSocket-Protocol`）の接続とロックダウン後の `session_revoked`、grant の loopback 判定・ロックダウン後の 403、`tests/client_bootstrap.rs` の 4 手順、bootstrap crate の grant/logout の順序。

## v0.2.0-alpha.27 — 2026-10-02（アルファ）

banto v2.1.1 に追従した（v2.0.0 → v2.1.0 → v2.1.1、経路 A のみ。Rust の `banto-*` と npm の `@banto/*` を同じタグに）。banto-hub の REST の wire・設定・DB は変わらない。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 変更（banto v2.1.0・v2.1.1 から banto-hub に入るもの）

- **ログインの同時検証に上限が付いた**（banto-server、banto #279）。ログイン要求は、検証（argon2）を待つ前に試行枠を予約し、処理中の試行も失敗回数と同じようにしきい値の判定に数える。同時に検証できる数は IP ごとに 4・全体で 8 までで、超えた要求は待たされず、通常のレート制限と同じ答え（`RateLimited`）を即座に返す。banto-hub の `POST /api/auth/login` は banto-server の `auth_routes` をそのまま使っているので、この上限が掛かる。
- **SSE の接続が開いたままでも、banto-server の `RunningServer::stop()` が完了する**（banto #283）。banto-hub（`apps/banto-hub/core/src/runtime.rs` の起動と停止）と ChronoGazer（`banto-serve`、Tauri の LAN サーバーの停止・再起動）は本番の経路で `banto_server::start` / `RunningServer::stop()` を使っているので、SSE の接続が開いていても停止が終わるようになる。
- **試運転モードへの切り替えで「別のユーザーでログインされました」が出なくなった**（`@banto/admin-core`、banto #308。#291 の続き）。`SessionController` が owner の変化を比べる対象は `kind === 'account'` の active だけになり、`publicViewer`・`local`・`commissioning` などは通知を立てず、最後の具体的な owner も更新しない。管理 UI を開いたままアカウントから試運転の合成セッションへ切り替わっても通知は出ない。アカウントから別のアカウントへの切り替えは従来どおり通知する。v2.1.0 の #291 が `kind: 'local'` だけを外していたのを、#308 で `account` 以外の全般に広げた。banto-hub に効くのは `commissioning` の除外。
- `@banto/admin-core` に `invalidateAll()` と型 `InvalidateReason` が加わった（banto #289。SSE の再接続後に購読中のリソースを再取得する上流の機能）。banto-hub 側のコードはこれらを使っていない。

### 変わらないもの

- **banto-hub の監査ログは変わらない。** 上流 v2.1.0 は「有効なセッションを終えない `POST /api/auth/logout` を監査に記録しない」（banto #278）を `banto-server` に入れたが、banto-hub は独自の `audit_logout_middleware`（`apps/banto-hub/core/src/rest.rs`）でログアウトを記録しており、この PR ではそこに手を入れていない。したがって未認証のログアウトも従来どおり記録される。
- SQLite のバックアップの保存先の変更（banto #280）は、banto-hub がバックアップ機能（`banto-admin-services` の `backup`）を使っていないため影響しない。

### 変更（内部）

- banto の依存（`banto-core` / `banto-storage` / `banto-server`、`@banto/*`）を `v2.0.0` から `v2.1.1` に上げた。`Cargo.lock` は banto の 4 crate の `version` と `source` のみ、`pnpm-lock.yaml` は `@banto/*` のみ（外部の依存は動かしていない）。ChronoGazer の `@banto/*` も同じタグに上げた（ChronoGazer 自体の版と変更履歴は無い）。

## v0.2.0-alpha.26 — 2026-10-02（アルファ）

banto v2.0.0 に追従した（v2 移行 PR1a・PR1d）。管理 UI の「誰がログインしているか」の確定を、banto の SessionController（`@banto/admin-core`）1 か所に寄せた。試運転モード（ロックダウン前）の合成セッションは、このアプリの方針（policy runner）が controller に `adopt` で確定し、ロックダウンで `end` する。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**サーバーの wire 変更なし**（管理 UI がログイン状態の確認に使う要求が `GET /api/auth/check` から `GET /api/auth/identity` に変わったが、どちらも従来からある banto のルート）。

### 変更（2026-10-02、banto v2.0.0 #260）

- **ログイン状態の確認は SessionController の `GET /api/auth/identity` の 1 往復になった**（v1 は `check()` + `getIdentity()` の 2 往復、タグモニタの再接続の失敗後は画面が自分で `/api/auth/check` を呼んでいた）。確認には 10 秒の期限があり、同時の確認は 1 本にまとまり、答えは開始時の資格情報と照合してから採る。確認できない（`500`・到達不能・期限切れ）ときは、画面とトークン（Remember me を含む）をそのままにして、controller が背景で確かめ続ける（1 秒から倍々で 30 秒まで）。その間に失効が確定すればログイン画面へ移る。
- **Remember me で別のタブがユーザーを切り替えたら、このタブも確定し直して画面をそのユーザーで作り直し、「別のユーザーでログインされました」と知らせる**（banto #257。方針は通知のみ＝ `OWNER_CHANGE_POLICY = 'rebuild'`、現場の共有端末で使われうるためのオーナー決定）。前のユーザーの画面の状態（未保存の入力を含む）は持ち越さない。試運転モード中は対象外（トークンで決まらない）。
- **保護画面は、確定したセッションの世代（generation）の間だけ描き、世代が変われば読み直す**（配線①・世代ゲート）。裏での失効の確定（SSE の `401`）・別タブの切り替え・ロックダウンのどれでも、画面が古いセッションのまま残らない。試運転モード中は毎回の読み込みで同じ合成セッションを確定し直すが世代は変わらないので、タグ画面などが作り直されることはない。
- **ロックダウンの後のログイン画面への移動を、試運転の合成セッションの終了（`end`）→ 確定 → ログイン画面、の順にした**。ロックダウンの前に取った ticket で終わらせ、移動が終わるまで世代の照合による読み直しを止める（読み直しが移動に勝たないように）。v1 はロックダウンの後に保存しているトークンを `logout()` で消していたが、v2 では消さない（有効なトークンが残っていれば、そのアカウントでそのまま続ける）。
- ログアウトは、ログアウトの後の確認で「セッション無し」が確定したときだけログイン画面へ移る（その間に別タブのログインが確定していれば留まり、知らせる）。試運転モード中のログアウトは v1 と同じ（トークンを捨ててログイン画面を見せる。試運転は終わらない）。
- エラー画面（ログイン状態を確認できなかったとき）の「再試行」は、ページ全体の再読み込みではなく画面内の読み直しにした（その間に確定したユーザーの変更を、戻ったときに知らせるため）。
- ログイン・初回セットアップが「別のセッションが先に確定した」を返したら、エラーではなく通知してそのセッションで開く。

### 変更（内部、2026-10-01〜10-02）

- banto の依存（`banto-core` / `banto-storage` / `banto-server`、`@banto/*`）を `v2.0.0` に上げた（Rust は PR1a #481、npm は PR1d）。`Cargo.lock` は banto の 4 crate の `version` と `source` のみ（PR1a）、`pnpm-lock.yaml` は banto-hub の `@banto/*` 5 パッケージのみ。banto-hub のバイナリへの Rust 側の影響は、起動ログの接続先 URL を bind に合うものだけにした（`lan_urls_for_bind`、banto #216）ことだけ。
- 管理 UI の試運転モードの判定（`sessionStore.commissioningMode`）は、controller の snapshot（`kind === 'commissioning'`）からの導出になった。独自のログイン状態の確認（`/api/auth/check` の直接の呼び出し・トークンの照合・single-flight・期限）は controller に寄せて削除した。

## v0.2.0-alpha.25 — 2026-09-28（アルファ）

banto v1.7.3 に追従した。`banto-storage` の `ORDER BY`（`apply_list_params` /
`append_order_by`）が末尾に一意キー（既定 `id`、`ColumnMap` に登録されていれば）を
足すようになり、並べ替え指定が無いときは一意キーの昇順で並ぶ（従来は `ORDER BY`
無し）。`WindowedListResource` の回復の改善と、InMemory の `DataProvider` /
grid の client sort の並びの規則をそろえる変更も含む。追加 API
`ColumnMap::unique_key` / `without_unique_key` / `unique_key_column` が使える
ようになったが、banto-industrial 側では未使用（現状の一覧はすべて既定の `id`
一意キーで問題ない、調査結果は PR 本文を参照）。banto-industrial 側の API・wire に
破壊的変更は無い。

上流の v1.7.3 には、admin-template 固有の修正（`systemInfoStore.available`、banto
#244）と、上流リポジトリの依存更新（banto #200〜#202）も含まれるが、これらは
banto-industrial には反映されない。このアプリに反映されるのは、共有パッケージ
（Rust の banto crate と `@banto/*`）の変更だけで、本リポジトリの推移的な依存は
据え置いている。

### 変更（内部、2026-09-28）

- banto の依存（`banto-core` / `banto-storage` / `banto-server`、`@banto/*`）を
  `v1.7.3` に上げた。`Cargo.lock` は banto の 4 crate（`banto-admin-services` /
  `banto-core` / `banto-server` / `banto-storage`）の `version` と `source` の
  みを手で書き換え、無関係な依存の付け替えを避けた（`cargo update -p` を使う
  と #450/#465 と同様に `windows-sys` 等が巻き込まれるため）。`pnpm-lock.yaml`
  は `pnpm install --lockfile-only` で更新し、変わったのは `@banto/*` の 5
  パッケージの `version`/`resolution`/`specifier` のみと確認した。

## v0.2.0-alpha.24 — 2026-09-26（アルファ）

**alpha.7 以降で最初に公開する版**（alpha.8〜alpha.23 は版を上げただけで、タグ・GitHub Release は作っていない。各版の変更は下の節を参照）。

banto v1.7.2 に追従し、ユーザーの削除・降格・パスワード変更・パスワードリセットで、そのアカウントの既存のセッションが終わるようにした（banto #204、v1.7.0 で導入）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

**wire の変更（クライアントの実装者は確認すること）**:

- セッションの照合ができないとき（DB が応答しない等）は `500`（#204 の追従）。API キーの照合ができないときも、MCP・`/api/v1/*`・`/api/sink/*` は `401` ではなく `500`、gRPC は `INTERNAL` ではなく `UNAVAILABLE`（#434）。どちらも一時的な障害なので、再試行し、キーやトークンを捨てないこと。
- トリップした API キーへの応答を、MCP と `/api/sink/*` で `401` から `403`（`key_tripped`）に変えた。REST のタグ空間は元から `403`、gRPC は元から `PERMISSION_DENIED`（#435）。
- 書き込み受付の有効化・無効化の応答に `persistence_warning`、状態に `write_persistence_warning` を足した（追加のみ、#433）。停止と再開が衝突したときの `409 write_control_stop_interrupted` を足した（#433）。
- 開いている WebSocket のストリーム（`/api/tag-stream`・`/api/v1/stream`）は、セッションや API キーが失効・期限切れ・トリップしたと確認できたら、close コード `1008` と理由文（`session_revoked` / `api_key_revoked` / `api_key_expired` / `api_key_tripped` / `api_key_not_found`）で閉じる（#430）。試運転モード（ロックダウン前）でトークン無しに開いた `/api/tag-stream` は、ロックダウンのあと理由文 `commissioning_ended` で閉じる（#440）。
- gRPC のストリーミング（`StreamValues` / `StreamEvents`）も、API キーが失効・期限切れ・トリップしたと確認できたら終わる。ステータスは接続時の拒否と同じで、失効・期限切れ・存在しないキーは `UNAUTHENTICATED`、トリップは `PERMISSION_DENIED`（`key_tripped`）（#442）。
- 監査ログ一覧 `POST /api/audit-log/list` に任意のクエリ `?asOfId=` を足し、応答に `asOfId` を足した（追加のみ。省略時は従来どおり、#428）。

### 修正（2026-09-24、banto v1.7.0 #204）

- **削除・降格・パスワードの変更やリセットをしても、そのアカウントでログイン済みのほかの端末のセッションが使えたままだった**。セッションはログイン時のロールを持ち続け、「ログインしたままにする」（Remember me）なら最長 30 日有効だった。`users` に認証の世代（`auth_epoch`）を足し、セッションをログイン時の「アカウント + 世代」に結び付けて、**要求のたびにアカウントと照合する**ようにした。ロールが変わる更新・パスワードの変更・リセットは、変更と同じ SQL 文で世代を進める。照合でアカウントが無い・世代が違えば、そのセッションは次の要求で `401` になり、ログイン画面へ戻る。一致すれば、DB の**今の**ロールで認可する。対象は管理 UI の API（`/api/*`）と、タグ空間 `/api/v1/*` をセッションで読む経路（API キーは従来どおり）。
- **自分のパスワード変更では、変更したセッションだけが続く**（ほかの端末のセッションは終わる）。表示名だけの変更では、セッションは終わらない。
- **DB が照合に答えられないときは、セッションを残したまま、その要求だけを失敗させる**（`500`）。画面は「ログイン状態を確認できませんでした」と再試行のボタンを出し、ログイン画面へは移らず、保存しているトークン（Remember me を含む）も消さない。
- **DB が応答しないときも、非常停止（`POST /api/write-control/disable`）だけは受け付ける**（#431）。照合をそのまま入れると、DB 障害のあいだ REST の非常停止まで `500` で通らなくなるため。それまで有効だった admin のセッションなら、照合できない（エラー・5 秒のタイムアウト）ときも停止を受け付け、監査の `detail` に `"sessionCheck": "unverified_stop_exception"` を残す。失効が確認できたセッションは拒否し、有効化（`enable`）など止める以外の操作は例外にしない。例外の対象はルート名ではなく、ハンドラの隣の宣言（`OperationKind::StopWrites`）で決める。MCP（API キー）の `set_write_control` は対象外（API キーには「それまで有効だった」ことを示すメモリ上の状態が無い）。
- **試運転モード（ロックダウン前）はトークンを発行しないので、今回の照合の対象外**。ロックダウンした時点から、ログインしたセッションはすべて照合される。
- 既存の DB は、起動時に `users.auth_epoch`（既存の行は 0）を足す。セッションはメモリにしか無いので、更新前のセッションの移行は無い（再起動でいずれにせよ切れる）。

### 修正（2026-09-24、#433）

- **非常停止（書き込み受付の無効化）を DB に保存できなかったとき、再起動で書き込み受付が有効に戻っていた**（#340 からの挙動）。状態を DB と、データディレクトリの状態ファイル `write-control-state.json`（一時ファイルに書いて `rename` する原子的な書き込み）の 2 か所に記録し、**起動時はどちらか一方でも無効（または読めない・壊れている）なら無効で起動する**ようにした（状態ファイルが無い既存環境は DB に従う）。無効化はどちらか一方に保存できれば成功（`200`、DB が応答しないときも状態ファイルに書ければ成功）とし、保存できなかった側を応答の `persistence_warning`・ログ・監査の `detail`（`persistedDb` / `persistedFile` / `dbError` / `fileError`）に出す。無効化の DB 保存は 5 秒で打ち切り、タイムアウト（`dbTimedOut`）として扱う（書き込みは裏で続け、次の有効化はその完了を待つ。有効化の保存には制限を付けない）。両方に失敗したときだけ従来どおり `500 write_control_persist_failed`。有効化は両方に保存できたときだけ受付を再開する。有効化は状態ファイルに「再開の途中」（`resumePending: true`、起動時は無効扱い。`writeEnabled: false` と組で書くので形式番号は 1 のまま）→ DB → 状態ファイルを有効、の順に保存し、**失敗した・確定前に落ちた有効化の後の再起動は必ず無効で起動する**（無効の記録が片方にしか無くても消さない。#439 レビュー）。有効化の保存中、またはロックや前の無効化の DB 保存を待っている間に無効化が来たら無効化を優先する（`409 write_control_stop_interrupted`。待機中なら何も保存しない。#439 レビュー）。起動時の食い違いと直近の保存の失敗は、起動ログと管理 UI の状態画面（`GET /api/v1/status` の `write_persistence_warning`）に出す。MCP の `set_write_control` も同じ処理を通る。
- **DB が落ちている間の MCP（API キー）の非常停止には例外を入れない**（#432 は対応しない、オーナー決定）。DB が落ちている間の停止は REST（ログイン済みの admin のセッション、#431）から行う、と運用ガイド §4 に説明を足した（API キー経由の書き込みは、その間もともと止まっている）。
- **API キーの照合そのものができない（DB エラー・5 秒のタイムアウト）とき、失効したキーと同じ `401` を返していた**（#434）。`401` を「キーが無効になった」と解釈するクライアントが、一時的な障害で再試行をやめたり、キーを捨てたりしうる。MCP・タグ空間 `/api/v1/*`・`/api/sink/*` は `500`（セッションの照合失敗と同じ `ApiError` の形）、gRPC は `UNAVAILABLE`（以前は `INTERNAL`）を返すようにした。無効なキー（失効・期限切れ・存在しない・トリップ）の応答は変えていない。判定は `ApiKeysService::check`（照合に 5 秒の上限、分類は純関数 `classify_lookup`）に寄せ、3 経路から使う。
- **トリップした API キーへの応答を 3 経路でそろえた**（#435）。**wire 変更: MCP（`POST /mcp`）と `/api/sink/*` は、トリップしたキーに `401` ではなく `403 {"error":"key_tripped"}` を返す**（タグ空間 `/api/v1/*` の既存の応答と同じ。gRPC は従来どおり `PERMISSION_DENIED`）。トリップは「認証はできたが今は使えない」状態で、admin が解除すれば同じキーで戻るので、失効（`401`）と区別する。失効・期限切れ・存在しないキーは `401` / `UNAUTHENTICATED`、照合できないときは #434 どおり `500` / `UNAVAILABLE`。応答は純関数 `api_key_verdict` の分類を、HTTP は `api_key_rejection_response`、gRPC は `api_key_rejection_status` の 1 か所で変換する。リポジトリ内のクライアント（banto-hub-sink・banto-tagclient）は `401` と `403` を同じ「認証の失敗」として扱っているので、変更は要らない。
- **開いている WebSocket のストリームが、開いた資格情報が使えなくなっても、切断まで値の配信を受け取り続けていた**（#430、認証は接続時だけだった）。API キーで開いたもの（`/api/v1/stream`）はキーを失効・トリップしても、期限が切れても、セッションで開いたもの（`/api/tag-stream` と `/api/v1/stream` のセッション経路）はアカウントを削除・降格しても、パスワードを変更・リセットしても閉じなかった。開いている間も 15 秒ごとに照合し直し、使えないと確認できたら close code `1008` と理由文で閉じる。API キーは `ApiKeysService::check` → `api_key_verdict`（#434 / #435 と同じ分類。理由文 `api_key_revoked` / `api_key_expired` / `api_key_tripped` / `api_key_not_found`）、セッションは banto v1.7.1 で公開された `AuthState::revalidate`（tyaro/banto#239。理由文 `session_revoked`。アイドルのタイマーを延ばさない。照合の途中で自分のパスワード変更によって付け替えられたセッションは閉じない）で照合する。照合できない（DB エラー・5 秒のタイムアウト）ときは閉じない。次の照合は照合が終わった時点から 1 周期後で、照合は配信と並行に進む（照合を待つ間も値の配信は止まらない）。タイマーはストリームごとに 1 つで、切断で照合中のものごと捨てる。
- **試運転モード（ロックダウン前）でトークン無しに開いた `/api/tag-stream` が、ロックダウンの後も切断まで値の配信を続けていた**（#440）。このストリームにも「今も試運転モードか」を照合する資格情報を持たせ、同じ周期・同じ仕組みで照合する。ロックダウンが確認できたら close code `1008`、理由文 `commissioning_ended` で閉じる（ロックダウンから 1 周期 + 照合 1 回以内）。照合は認証層が素通しを決めるのと同じプロセス内のフラグを読むので、失敗しない（DB の障害の影響を受けない）。ロックダウンの操作と同時に閉じる通知は入れていない。
- **gRPC のストリーミング（`StreamValues` / `StreamEvents`）が、接続時にしか API キーを検証せず、失効・トリップしても切断まで配信を続けていた**（#442）。WebSocket と同じ再検証（15 秒ごと・照合 1 回の上限 5 秒・次の期限は照合が終わってから・照合は配信と並行・照合できないときは続ける）を使い、失効・期限切れ・存在しないキーは `UNAUTHENTICATED`、トリップは `PERMISSION_DENIED`（`key_tripped`）でストリームを終える。値の送信キューが満杯でも、このステータスが先に届く。あわせて、クライアントが切断したらすぐ止まるようにした（以前の `StreamEvents` は、次のイベントを送ろうとして初めて切断に気づいていた）。gRPC はセッションでは開けないので、セッションの経路は無い。

### 修正（2026-09-25、#441）

- **管理 UI のタグモニタが、close `1008`（#430）で閉じられたストリームにも再接続を繰り返していた**。失効したセッションでは再接続が認証で拒否され続け、画面は「再接続中…」のまま理由も出なかった。`1008` を受けたら再接続をやめる。理由文が `session_revoked`（と、今後足す `commissioning_ended`）なら、画面を開いたときと同じルートガード（`resolveProtectedSession`、banto #204）でログイン状態を確かめ直し、失効ならログイン画面へ移る。照合できなければ再試行付きのエラー画面を出し、保存しているトークンは消さない。まだ有効なら購読を再開する。`api_key_*` と未知の理由文は、理由を状態の行に出して止まり、「再接続」ボタンで再開できる。`1008` 以外（ネットワークの一時的な切断・`1013` のバックプレッシャ切断など）は従来どおり再接続する。判断は純関数 `classifyStreamClose`（`streamClose.ts`）。複数のストリームが同時に閉じても、ログイン状態の確認は 1 回にまとめる。止まっている間（再開待ち・確認中）の表は、列名を「最終受信値」「品質（受信時）」にし、品質を「陳腐化（受信時: 良好）」のように出して今の値に見せない（再開後は次のスナップショットまで `--`）。

### 修正（2026-09-25、#445）

- **ストリームが切れている間にセッションが失効すると、管理 UI のタグモニタが再接続を繰り返していた**（#441 の残り）。再接続のハンドシェイクは認証で拒否されるが、ブラウザの WebSocket からは理由が見えず `1006` にしかならないため、通常の切断と区別できなかった。開く前に閉じた再接続を数え、**2 回続けて失敗したら、画面も認証の状態も動かさずにログイン状態を確かめる**（試運転モードの状態はルートガードと同じ判定。照合は開始時のトークンで `/api/auth/check` を直接呼び、`check()` と同じ分類をする純関数 `classifySessionCheckResponse`。`check()` は `401` で保存しているトークンを消すので使わない。確認の全体で 10 秒の期限を共有し、試運転の状態の取得（`/api/commissioning/status`）と照合の両方の要求を同じ `AbortSignal` で止め、確認の最中にトークンが変わったら結果を使わない）。失効を確認できたら再接続をやめ、`1008` + `session_revoked` と同じ経路（ルートガードを走らせ直して `/login` へ）に合流する。まだ有効なら再接続を続け、確認を始めた後の失敗だけを残す。照合できない（ネットワークの切断が続いている・`500`・10 秒で返らない）なら、エラー画面へは移らずにバックオフを守って再接続を続ける（確認は再接続 1 回につき高々 1 回）。確認の最中の失敗は確認の前の結果で打ち消さず、結果の後にすぐ確かめ直す。接続が開いたら数え直し、確認の途中で接続が開いた・画面を離れたときは、返ってきた結果を捨てる。トークンで繋いでいたのに再接続の時点でトークンが消えていたら（ほかの経路の `401`・ほかのタブのログアウト）、未ログインの待ちとは区別して、待ち続けずにルートガードの確認へ進む。判断は純関数 `shouldProbeSession` / `decideAfterSessionProbe`（`streamClose.ts`）。失効に気づくまでは、切断の直後なら約 3 秒、最悪でも失効から再接続 2 回ぶん（最大 60 秒）+ 確認 1 回。

### 修正（2026-09-25、#428）

- **管理 UI の監査ログ一覧（`/audit-log`）のブロック取得の欠陥を直した**（chronogazer の #410 / PR #427 と同じ欠陥・同じ直し方。修正前の画面のクラスを vitest で回して再現を確認）。(1) 初回の取得に失敗すると回復できず（「再読み込み」が無く、件数が 0 のあいだは要求も出なかった）、絞り込みで 0 件にしたあと条件を外しても 0 件のままだった。(2) 取得の合間に記録が増えるとブロックの境目で行が重複して末尾が漏れ、保持期間の削除と重なると行が欠けた。(3) 取得の失敗は 4 秒で消える通知だけで、未取得・失敗・正常な 0 件を区別できなかった。(4) 同じ秒に記録された行の並びが SQL で決まっておらず、絞り込むと新しい順の一覧でも古い順に並んだ。一覧の最初の応答で境界（`asOfId` = その時点の最大 `id`）を固定して後続のブロックに渡し、並びの最後に `id` を足して一意にし、境界・行・件数を 1 つの読み取りトランザクションで取るようにした。画面には「再読み込み」を常に出し、件数は「読み込み中 / 読み込めていない / N 件」を分け、失敗はそのブロックが読めるまで残す（1 ブロックの読み取りは 15 秒で打ち切る）。取得の途中で保持期間の削除が入ったら、ずれた行を取り込まずに続きの読み込みを止め、「再読み込み」を案内する。一覧の取得のたびに走っていた保持期間の削除は、境界付きの取得（2 ブロック目以降）では走らせないようにした（保持件数の上限に張り付くと、記録が増えるたびに続きの読み込みが止まるため。一覧を開いたとき・「再読み込み」・起動時・24 時間ごとの削除は従来どおり）。**wire（追加のみ）**: `POST /api/audit-log/list` は任意のクエリ `?asOfId=` を受け、応答に `asOfId` を足した。省略すると従来どおり全行が対象（権限は admin のまま）。

### 修正（2026-09-26、banto v1.7.2 #241）

- **タグモニタ以外の画面を開いているときにセッションが失効しても、画面が次の遷移までそのまま残っていた**。失効したセッションでの API はサーバーが `401` で拒否するので認可は破られていなかったが、画面はログイン画面へ移らず、管理 UI の SSE（`/api/events`）は失効したトークンで 3 秒ごとに再接続を続けていた。banto v1.7.2 に上げ、保護ルートのレイアウト（`(app)/+layout.svelte`）で `onSessionEnded` を購読してルートガードを走らせ直すようにした。SSE の再接続が `401` で拒否されたら、`/api/auth/check` で失効を確認し（`200 false` でも保存しているトークンを消す）、ログイン画面へ移る。SSE はそのトークンでの再試行をやめる。サーバーの SSE の再検証は 15 秒ごとなので、失効から 20 秒ほどで移る。タグモニタの経路（#441 / #445）はそのまま。ChronoGazer（LAN のブラウザ）にも同じ 1 行を足した。デスクトップ（Tauri）はこの経路を持たないので変わらない。

### 変更（内部、2026-09-24）

- banto の依存（`banto-core` / `banto-storage` / `banto-server`、`@banto/*`）を `v1.7.2` に上げた（2026-09-26。セッション失効の banto #204 は v1.7.0、グリッドで画面を開いた直後の行クリックを取りこぼす不具合の修正 banto #236 と、アイドルのタイマーを延ばさずにセッションを再検証する `AuthState::revalidate` の公開 banto #239 は v1.7.1、開いている画面への失効の通知 banto #241 は v1.7.2）。未保存の変更の確認（banto #214、`@banto/forms` の `guardUnsavedChanges`）の画面への適用は次の PR で行う。

## v0.2.0-alpha.23 — 2026-09-24（アルファ）

時系列データの保存層（banto-tstore）が、検索範囲によって読み出しで取りこぼす時刻の行を書き込み時に拒否するようにした（issue #424、オーナー決定 案 A）。banto-hub の収集（banto-collect）に効く。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**wire 変更なし**。

### 修正（2026-09-24、#424）

- **行の記録時刻とデータファイルの日付を、契約として揃えた**。データファイルは名前の日付だけで選ばれる（読み出しの候補選び、保持期間の削除とも、ファイルを開かずに判断する）ため、ファイルの日付から離れた時刻の行は、**その時刻だけを含む狭い期間を指定するとファイルが候補から外れ、行を取りこぼしていた**（ファイルの日付も含む広い期間なら読めるので、期間の取り方で結果が変わっていた）。書き込み（`TsWriter::append`）は、読み出しの候補選びと同じ述語・同じ余白の定数で判定し、外れた行（ファイルの日付の UTC 0 時から −24h〜+48h の外）をエラー（`PtimeOutsideFileDate`）で拒否する。これで、**受け付けた行は、その時刻を含むどの期間を指定してもファイルの選択から漏れない**。拒否した行はバッファにも入れず、書かない。ただし、判定の前に行う通常の日付の切り替え（それまでの未書き込みの行の書き出しと、新しい日付のファイルへの切り替え）は起こりうる。日付が変わっていなければ、開いているファイルや他の未書き込みの行はそのまま。
- **通常の収集は挙動が変わらない**。記録時刻はファイルの日付を決めるのと同じ時計から取るので、日付の変わり目・夏時間・時計の巻き戻し（NTP・手動修正）では拒否されない（テストで確認）。拒否されるのは、記録時刻を取ってから書き込むまでの間に時計が大きく（24h − |UTC オフセット| 以上）飛んだ瞬間の 1 サンプルだけで、これは**捨てる**。収集は既存の「書き込み失敗」として扱い（ログ出力と、失敗の始まり・復旧のイベント）、次の書き込みから戻る。収集は止まらず、捨てたサンプルの再試行もしない。

## v0.2.0-alpha.22 — 2026-09-24（アルファ）

狭幅の退避ツリー（`SplitPane.svelte`）も、開く遷移に `visibility` を載せない形に揃えた（issue #421、#399/#420 と同型）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**wire 変更なし**（フロントエンドのみ）。

### 修正（2026-09-24、#421）

- **`SplitPane.svelte`（タグ登録・タグモニタの狭幅退避ツリー）が、開く遷移でも `visibility` を 0.2s かけて遷移させていた**（#399 で直したサイドバーと同じ書き方）。Esc の層判定（`escLayering.ts`）はこのペインを層として扱わないため #399 と同じ誤動作は起きないが、開いた直後にペイン内の最初の要素へフォーカスを移す `SplitPane.svelte` 内の処理（`focusFirstInLeftPane()`）が、`visibility: hidden` のままの一瞬に `.focus()` を呼び空振りする余地があった。`Sidebar.svelte` と同じ形（`.open` 側だけ `visibility 0s`、閉じる側だけ遷移）に揃えた。見た目のスライドは変わらない。

## v0.2.0-alpha.21 — 2026-09-23（アルファ）

狭幅でサイドバーを開いた直後の Esc が、サイドバーより先に退避ツリーを閉じることがある不具合を直した（issue #399）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**wire 変更なし**（フロントエンドのみ）。

### 修正（2026-09-23、#399）

- **狭幅（≤900px）でサイドバー（☰）を開いた直後に Esc を押すと、手前のサイドバーではなく下の退避ツリーが閉じることがあった**。サイドバーの `visibility` を開くときも 0.2s かけて遷移させていたため、開いてから最初の描画フレームが進むまで「非表示」扱いのままになり、Esc の層判定がサイドバーを見落としていた（退避ツリーの中にフォーカスがあるときに踏む）。開くときは即座に表示扱いにし、閉じるときだけ従来どおり遷移の最後に非表示へ切り替える。見た目のスライドは変わらない。CI の E2E でだけ時々落ちていたテスト（`banto-hub-viewport-tree-offcanvas.spec.ts` のテスト31）の原因がこれだった。

## v0.2.0-alpha.20 — 2026-09-16（アルファ）

狭幅（≤900px）でタグ登録・タグモニタの左ツリーをオフキャンバスへ退避するようにした（issue #378）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**wire 変更なし**（フロントエンドのみ）。

### 変更（2026-09-16、#378）

- **狭幅ではタグ登録・タグモニタの左ツリーが画面外へ退避し、グリッドが全幅を使えるようになった**。400px 幅では固定 280px の左ツリーに押されてグリッドに約 120px しか残らず、行がクリックできなかった（#375 の E2E を書く過程で実測）。退避の型はサイドバーのオフキャンバス（≤900px）と同じで、境界も同じ `(max-width: 900px)` — 新しいブレークポイントは作っていない。
- **ツリーはツールバーの「📁 ツリー」ボタンで開き、グリッドの上に重なって出る**。ノード（接続・収集グループ・すべて）を選ぶと自動で閉じ、Esc とバックドロップのクリックでも閉じる。閉じたあとはフォーカスが開いたボタンへ戻る。閉じていても何で絞り込まれているかが分かるよう、ボタンの隣に現在の選択（接続名 / グループ名 /「すべて」）を出す。
- **広幅の見た目・操作は変わらない**（DOM・CSS とも従来どおりの2ペイン固定）。リサイズ可能なスプリッタは引き続き入れていない（2026-08-08 の見送りを維持）。タブ切替も採らなかった。

### 変更（内部、2026-09-16、#378）

- 退避は汎用部品 `SplitPane.svelte` 側に実装し、タグ登録とタグモニタで共有する。**同部品はアプリ非依存の規約を維持**し、狭幅かどうかは `narrow` prop で受け取る（`mobileNavStore` を import しない）。追加した props は `narrow` / `leftOpen`（`$bindable`）/ `leftLabel` / `leftId` / `focusFallback`（ペインが退避して不活性になるとき、中にフォーカスがあれば呼び出し側が返す要素へ逃がす）。
- Esc は「開いている退避ツリーが最優先」で、左ペインの `keydown` で `stopPropagation` して他の Esc ハンドラ（「一覧から挿入」トグル・式欄の補完）へ届かせない。閉じているときは何もしない。手前に出るモーダル（`Drawer`/`Modal`、z-index 900）が開いているときはそちらに譲る（退避パネルは 610、バックドロップ 600）。

## v0.2.0-alpha.19 — 2026-09-16（アルファ）

演算タグの式欄にセグメント補完を追加した（issue #342 段階B）。これで #342 の 3 段階（A: 式チェック API / B: セグメント補完 / C: 一覧から挿入）がすべて揃った。配布物の構成・前提ランタイムは alpha.3 以降と同じ。**wire 追加**: `GET /api/tags/expression/functions`（既存 API の互換は維持）。

### 追加（2026-09-16、#342 段階B）

- **演算タグの式欄でセグメント補完ができるようになった**。キャレット直前の字面から「いま何を補完すべきか」（接続名 / 収集グループ名 / タグ名）を判定し、候補をポップアップで出す。接続・グループを確定すると**名前 + `.`** が入ってそのまま次の階層が開き、タグを確定すると参照が完成して閉じる。確定は Enter / Tab / クリック、移動は ↑↓。挿入は「一覧から挿入」と同じ作法なので、確定のたびに段階Aのライブチェックが走る。
- **開くきっかけはドットの入力・2文字以上の入力・`Ctrl+Space`・`Ctrl+.`**。`Ctrl+Space` は Linux の ibus や Windows の IME が入力ソース切り替えに取ることがありアプリまで届かない環境があるため、`Ctrl+.` を併用できるようにしてある。**IME 変換中は開かない**（段階Aのチェックと同じ抑止）。
- **組み込み関数（`if`/`min`/`max`/`abs`/`round`/`clamp`/`bit`）も第1セグメントの候補に混ざる**（接続名のあと）。確定すると `name(` が入る。呼び出し形と1行説明も候補に添えて出す。
- **候補に出さないもの**: 式で表せない名前（日本語名・末尾ハイフンなど）と、段階C と同じ除外4種（自タグ・式で表せない名前・文字列型・循環）。段階C の行クリックが「淡色＋クリック時にトースト」なのに対し、**補完では最初から出さない**（打鍵の続きに出るものなので、選べない候補は矢印キーで踏むぶんだけ邪魔になるため）。
- **補完は狭幅の中央モーダルでも効く**（キーボードだけで完結し、グリッドを使わないため）。広幅の右ペイン限定である「一覧から挿入」トグルとはこの点が違う。
- **`Esc` はポップアップが開いている間はポップアップだけを閉じる**（「一覧から挿入」トグルは ON のまま）。ポップアップが閉じているときの `Esc` は従来どおりトグルを OFF にする。

### 追加（wire、2026-09-16、#342 段階B）

- **`GET /api/tags/expression/functions`**（editor 以上 - `POST /api/tags/expression/check` と同じ認可）を追加した。応答は `{ "functions": [{ "name", "arity", "signature", "description" }] }`。**組み込み関数の表は `banto-expr` の1箇所**（型検査が関数名と引数個数を引くのと同じ表）を正とし、それをこの API で UI へ配る - フロントエンドに関数表を書き写さない（2つに割れてドリフトするのを避けるため）。内容は静的なのでクライアントは1回取得してキャッシュする。**MCP には追加していない**（補完は UI 専用）。

### 変更（内部、2026-09-16、#342 段階B）

- `banto-expr` の組み込み関数表を `pub const BUILTIN_FUNCTIONS: &[BuiltinFunction]`（名前・引数個数・呼び出し形・説明）として公開した。型検査（`check_call`）は引き続きこの表から名前と引数個数を引く（表を2つにしない）。引数の型検査は従来どおり関数ごとの `match`。
- タグ名の「式に書けるか」判定をセグメント単位（`isExpressionRepresentableSegment`）へ切り出し、完全名の判定（`isExpressionRepresentableName`、段階C）もそれを使う形に書き直した（判定を2箇所に分けない）。
- contenteditable 化は採らなかった（issue #342 の「見送り」のとおり。`textarea` + ポップアップのまま）。参照の stable ID 化も別論点として扱わない。

## v0.2.0-alpha.18 — 2026-09-15（アルファ）

演算タグの式欄に「一覧から挿入」を追加した（issue #342 段階C。段階B「セグメント補完」は未着手）。あわせてタグの新規作成フォームも非モーダルの右ペインへ移した（#375 の続き）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。既存 API・wire は無変更（フロントエンドのみ）。

### 追加（2026-09-15、#342 段階C）

- **演算タグの式欄に「一覧から挿入」トグルを追加した**（`tagKind === 'computed'` かつフォームが右ペインに出ているときのみ表示）。ON の間だけ中央グリッドの行クリックが「そのタグの完全名を式欄のキャレット位置へ挿入」になり、**編集対象は切り替わらない**（破棄確認も出ない）。挿入後もフォーカスは式欄に残り、段階Aの式チェックがそのまま走る。
- **挿入できないタグはクリックしても挿入せず、理由をトーストで出す**: 自タグ・式で表せない名前のタグ（日本語名・空白入り・末尾ハイフンなど - レジストリの名前検証は式の識別子文法より広い）・文字列型タグ・（推移的に）自タグを参照している演算タグ（＝循環）。ON の間はこれらの行を淡色にする。**この判定は UI の補助で、正は段階Aのサーバチェック**（`error.kind` の `cycle`/`string_ref`）。
- トグルが自動で OFF になるのは、ペインを閉じた／編集対象が変わった／タグ種別が `computed` 以外になった／狭幅へ移った／表編集モード・複数選択モードへ入った／**Esc**（ペイン自体は閉じない）。**表編集モード・複数選択モードとは相互排他**で、そのあいだトグル自体が押せない（どちらも行クリックの意味が競合するため。これらのモードを自動で終了させることはしない）。
- issue 本文の原案（`ConnectionTree` を3階層にしてツリーのタグをクリックする）は採らなかった。#375 で編集フォームが非モーダルになり、既存の2階層ツリー＋グリッドのまま「グループで絞って行をクリック」で足りるため（2026-09-15 オーナー決定）。ツリーの構造は変更していない。

### 修正（2026-09-16、#342 段階C）

- **`-` に隣接するタグ参照の見落としを修正した**。式からタグ参照を抽出するクライアント側の近似正規表現（`tagDeleteImpact.ts`）が「直前が `-`」の候補を一律に除外していたため、`1-line1.fast.tag`・`-line1.fast.tag`・`(a.b.c)-line1.fast.tag` のように演算子の `-` に隣接する参照を見落としていた。影響は (1) 「一覧から挿入」の循環除外が効かず、循環になるタグを挿入できてしまう（保存時はサーバーが `cycle` で拒否する）、(2) **タグ削除前の参照影響表示（TAG-UX-C、alpha 以前からの既存バグ）でその形の参照元を見落とす**、の2点。`-` を識別子へ吸収するのは「直前が識別子のときだけ」という lexer の規則（`a-line1.fast.tag` の参照は `a-line1.fast.tag`）に合わせて判定を直し、期待値は `crates/banto-expr/tests/compile.rs` に実 lexer 対象のテストとして固定した。wire・サーバー側の挙動は無変更。

### 変更（2026-09-15、#375 の続き）

- **タグの新規作成フォームも広幅では非モーダルの右ペインへ移した**（編集・連続登録と同じ型・同じ幅 480px）。新しい演算タグの式を書く場面が一番多いのが新規作成で、「一覧から挿入」は非モーダルでしか成立しないため。
- **狭幅（≤900px）では従来どおり中央モーダル**（`Modal.svelte`）へフォールバックする。トグルはこのとき出さない（オーバーレイの下のグリッドを触れないため）。
- 「登録して次へ」「登録して閉じる」や複製元差分パネル・preflight 表示など、新規作成の挙動そのものは変更していない（入れ物が変わっただけ）。構造体展開・CSV 取り込みは引き続きモーダル。

## v0.2.0-alpha.17 — 2026-09-15（アルファ）

オーナー報告「編集中に左ツリーと中央グリッドを見られない」の解消（issue #375）。タグ画面の「編集」「連続登録」をモーダルの Drawer から非モーダルの右ペインへ移した。配布物の構成・前提ランタイムは alpha.3 以降と同じ。既存 API・wire は無変更（フロントエンドのみ）。

### 変更（2026-09-15、#375）

- **タグの編集と連続登録を非モーダルの右ペインへ移した**。オーバーレイを持たないので、編集中も左ツリーと中央グリッドをそのまま操作できる。幅は固定（編集 480px / 連続登録 640px — 従来の Drawer と同じ値）で、リサイズ可能スプリッタは入れていない。
- **Esc ではペインを閉じない**。閉じるのは明示的な「閉じる」ボタンと、連続登録の登録成功後だけ。開いた瞬間にフォーカスを奪うこともしない（`role="dialog"`/`aria-modal` は付けず、`<aside aria-label>` にした）。
- **狭幅（≤900px）は従来どおりオーバーレイの Drawer へフォールバックする**。ブレークポイントはサイドバーのオフキャンバス化と同じ `mobileNavStore.isNarrow` を流用し、新設していない。
- **構造体展開と CSV 取り込みはモーダルのまま**（一過性のウィザードのため）。接続・収集グループ・Sink グループの Drawer も今回は変更なし。
- 未保存のまま別タグを選んだときの確認（`selectTag` → `confirmDiscardIfNeeded`）は現行どおり。保存・検証・エラー表示・式チェックの各経路も無変更で、マークアップの入れ物が変わっただけ。

## v0.2.0-alpha.16 — 2026-09-15（アルファ）

オーナー報告「設定中に操作ミスで閉じてしまい最初からやり直しになる」の修正。`Drawer.svelte`/`Modal.svelte` が未保存の変更中は Esc・オーバーレイクリックでは閉じないようにした。配布物の構成・前提ランタイムは alpha.3 以降と同じ。既存 API・wire は無変更（フロントエンドのみ）。

### 修正（2026-09-15）

- **未保存のとき Esc・オーバーレイクリックで Drawer/Modal を閉じないようにした**。`Drawer.svelte`/`Modal.svelte` に `dirty` prop を追加し、`true` の間はこの2経路を無効化する - `×` ボタン経由の確認（`onRequestClose`）はそのまま塞がない。
- **接続 Drawer・収集グループ Drawer・Sink グループ Drawer には未保存確認そのものが無かった不具合を修正**。`ConnectionDrawer.svelte`/`CollectionGroupDrawer.svelte`/`SinkGroupDrawer.svelte` の `onRequestClose` はこれまで busy 判定のみで、未保存の入力があっても Esc・オーバーレイクリック・`×` のいずれでも確認なしに即閉じていた。タグ編集画面と同じ `isFormDirty` ベースの破棄確認（`window.confirm('変更を破棄しますか？')`）を追加した。新規作成ウィザード（3ステップ）でも同様に効く。
- タグ編集 Drawer は既存の未保存確認（`confirmDiscardIfNeeded`）に変更なし - 今回は Esc・オーバーレイクリックの誤爆防止を追加しただけ。
- ペイン構成（右ペイン常設化）の見直しは別 issue で扱う。

## v0.2.0-alpha.15 — 2026-09-15（アルファ）

演算タグの式チェック API・エラー位置のインライン表示・ライブプレビューを追加した（issue #342 段階A。段階B「セグメント補完」・段階C「ツリーからの挿入」は別 PR）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。既存 API・wire は無変更（今回は追加のみ）。

### 追加（2026-09-15、#342 段階A）

- **`POST /api/tags/expression/check`**（管理系ルーター、editor 以上）: 演算タグの式1本を保存せずに検証する。body は `{ expression, externalName? }`、応答は常に 200 で `{ ok, resultType, refs, preview, error }`（式が不正でも `ok: false` で返す - プレビュー用 API のため HTTP エラーにしない）。構文・型検査に加え、参照タグの存在確認・型/単位の解決・文字列タグ参照の拒否、`externalName` 指定時の循環参照判定、現在値による試算（参照が全件 Good のときだけ）を行う。
- **MCP ツール `check_expression`**（admin スコープ必須）: REST と同じ検証ロジックを共有する（`crate::rest::evaluate_expression_check`）。MCP ツール数は 37 → 38。
- **管理 UI（タグ登録画面）**: 演算タグの式欄が入力のたびに 300ms debounce で上記 API を叩き、構文・型エラーの位置（`pos`、バイト = 文字オフセット）に下線を表示し、結果型・参照タグ一覧（型・単位）・試算値をその場でプレビューする。IME 変換中は送信しない。エラーメッセージはクリック可能で、クリックしたときだけキャレットがエラー位置へ移動する（issue 原文の「入力のたびに自動でキャレットを飛ばす」は打鍵の邪魔になるため見送った）。

## v0.2.0-alpha.14 — 2026-09-15（アルファ）

banto-hub の管理 UI「設定」画面を、上流テンプレート v1.6.0（#358 で追従）と同じカテゴリ別ルートへ分割した（issue #359 の banto-hub 分。chronogazer・relay-wright への展開は別 PR）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。API・DB・wire は無変更。

### 変更（2026-09-15、#359）

- **管理 UI の設定画面をカテゴリ別ルートへ分割**。`/settings` は `/settings/{appearance,account,connectivity,data,security}` の実ルートに分かれ、`/settings` 自体と非可視カテゴリへの直接遷移は先頭の可視カテゴリへ 307 redirect する（**ブックマークは引き続き有効**）。カテゴリナビは 1024px 以上で左レール（sticky）、それ未満で横タブ。
- カテゴリ割り当て: テーマ/プリセット→`appearance`、アカウント（パスワード変更）→`account`、MQTT 発行/QoS・gRPC→`connectivity`、データ保持・構成の保存/読み込み（バックアップ）→`data`、試運転モードのロックダウン→`security`。
- コマンドパレット `config.import` の誘導先が `/settings#config-package` から **`/settings/data#config-package`** に変わった（`id="config-package"` の要素自体は無改変）。
- 各設定セクションの markup・文言・API は変更していない（section 単位のコンポーネント分割のみ）。ページ全体で見るとカテゴリナビとルートのラッパー（`.settings-layout` 等）が新たに加わっている（PR #371 の Copilot レビュー指摘を受けて記述を訂正）。

## v0.2.0-alpha.13 — 2026-09-15（アルファ）

PLC が到達不能の間、`collect_events` に `plc_reconnected` と `plc_disconnected` が収集周期ごとにフラップし続ける不具合の修正。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 修正

- **PLC 到達不能中に `plc_reconnected`/`plc_disconnected` が毎秒フラップする不具合を修正**（#344）。抜線などで PLC が落ちている間、接続ごとに毎秒 1 組（1000ms 周期・2 接続で約 13,000 件/時）がイベントに積まれ続け、実際の再接続と区別できず、長時間の機器断で DB 肥大とイベント API の応答劣化を招いていた。原因は hub の `BrokerReadClient::connect()` が broker セッションの実状態を見ずに常に即 `Ok` を返していたこと - 収集ティックの読み取りが broker の `Disconnected` で失敗 → `plc_disconnected` → 直後の再接続が無条件に成功 → `plc_reconnected` → 次のティックでまた失敗、の繰り返しだった（broker 自身の再接続バックオフ 12〜15 秒とは無関係）。
  - `BrokerReadClient::connect()` は broker の `status_watch` を見るようになった。`Connected` なら即成功、`Reconnecting` なら 3 秒まで復帰を待ち、間に合わなければ失敗を返す（`Stopped`・broker タスク終了は即失敗）。これにより収集側のバックオフ（1s → 30s）が本来の役目を果たし、断のあいだ状態が `Connected` へ戻らなくなる。
  - **`plc_reconnected` の意味を明確化**: 「接続に成功した瞬間」ではなく **「切断後、最初の読み取りが成功した時点」** に 1 回だけ記録する。`ts` はその読み取りティックの時刻。`plc_disconnected` も同様に、既に記録済みの断が続いているあいだは再記録しない。実機・シミュレータどちらの経路でも同じ規則（`banto-collect` の接続タスク側で実装）。
- **wire 変更なし**。`collect_events.kind` の値・REST/gRPC/WS のスキーマはいずれも変更していない。変わったのは「いつ何件記録されるか」だけで、`plc_reconnected` を監視している下流（Thermal Monitor、DB Sink 経由の集計）は、これまで毎秒届いていた偽の再接続が届かなくなる。

### 既知の制限（アルファ）

alpha.11 と同じ。

## v0.2.0-alpha.12 — 2026-09-15（アルファ）

alpha.10（#335）で外部への読み取り出力のシミュレーションゲートを撤廃したため、どの経路からも参照されなくなっていた T15-3「テスト出力」（`test_output`）機構を撤去した。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 変更（2026-09-15、#362）

- **`TestOutputControl`・REST の `POST /api/test-output/{enable,disable}`・`GET /api/v1/status`/`GET /api/status` の `test_output`/`testOutput`・gRPC `StreamValuesRequest.test_output`・`ValueBatch.simulation`/`run_id` を機構ごと撤去した**。`apps/banto-hub/core/src/test_output.rs` を削除。`CollectionController`/`GrpcService`/`MqttPublisher` の test_output 連動配線もすべて削除。
- **wire 変更（破壊的）**: `GET /api/v1/status`・`GET /api/status` の応答から `test_output`/`testOutput` フィールドが消える。`POST /api/test-output/enable`・`POST /api/test-output/disable` は 404 になる。gRPC proto の `StreamValuesRequest.test_output`（旧 field 4）・`ValueBatch.simulation`（旧 field 3）・`ValueBatch.run_id`（旧 field 4）は `reserved` 化し、これらのフィールドを送っても無視される（送信自体は失敗しない）。
- MQTT publish・WebSocket（`/api/v1/stream`）は #364（alpha.10）までに「run mode によらず常時配信」へ移行済みで、本リリースでの追加変更は無い。

### 既知の制限（アルファ）

alpha.11 と同じ。

## v0.2.0-alpha.11 — 2026-09-15（アルファ）

シミュレーションデバイスのタグへの外部書き込みを、拒否せず PC 上のシミュレータへ反映するようにした。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 変更（2026-09-15 オーナー決定、#363）

- **シミュレーションデバイス（接続単位 `simulation: true`、および全シミュレーション運転中の接続）のタグへの外部書き込み（REST `POST /api/v1/values/{tag}` とバッチ、gRPC `WriteValue`、MCP）を拒否せず、PC 上の in-process シミュレータへ反映する**。実機が無い状態で SCADA 等のクライアントが書き込み経路まで試験できるようにするため。#335 で「外部出力＝読み取り出力であって PLC 書き込みではない」と整理したことに伴う追加決定。
- **実機向けの護りはすべてそのまま**適用する（per-tag `writable`、API キーの `write` スコープ、実効 enabled、プロトコル、`write_enabled`（受付トグル）、レート制限とトリップ、値変換・レンジ検査、log-before-write 監査、収集停止中の fail-closed）。撤去したのは「シミュレーション中は拒否」の 1 段（旧ゲート 4）だけ。
- **`banto-plc` のシミュレータが書き込みコマンドに対応**: Modbus は FC5（single coil）/ FC6（single register）/ FC15（multiple coils）/ FC16（multiple registers）、SLMP はデバイス一括書き込み `0x1401`（ワード単位・ビット単位の両サブコマンド）。
- **書いた番地は「保持（held）」される**: ワイヤ経由で書き込まれた番地は `banto-collect` のランプ波生成（100ms 周期、先頭 16 番地）の更新対象から外れるため、書いた値が次のポーリング・`GET /api/v1/values/{tag}/read-now` でそのまま読み戻せる。書いていない隣の番地はランプで動き続ける。保持はシミュレータインスタンスの寿命と同じで、接続の `simulation` 切替や全シミュレーション運転の開始・停止で消える。
- **wire 変更**: エラーコード `simulation_write_rejected`（REST 503 / gRPC `UNAVAILABLE`）は**返らなくなった**。このコードで分岐していた外部クライアントは、その分岐が不要になる。
- **監査**: log-before-write の `detail` に書き込み先の種別を記録するようにした（成功時 `{"target":"simulator"}` / `{"target":"plc"}`、失敗時は `{"target":"...","detail":"失敗理由"}`）。DB スキーマの変更（カラム追加）は無し。

### 既知の制限（アルファ）

alpha.9 と同じ。

## v0.2.0-alpha.10 — 2026-09-15（アルファ）

API キー経由の catalog/REST から computed タグとシミュレーション値が消えていた不具合の修正 + 外部への読み取り出力のシミュレーションゲート撤廃。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 修正

- **API キー経由の `GET /api/v1/tags`（catalog）から computed タグが常に消えていた不具合を修正**（#335）。原因は `value_source_for_tag` が computed タグに実行状態を問わず常に `derived_simulation` を返し、「シミュレーション由来の値は外部出力しない」というフィルタ（`api_key_external_output_allowed`）へ恒久的に引っかかっていたこと。同じフィルタの先頭 `if entry.simulation { return false; }` により、接続単位で simulation 設定済みの PLC タグも収集停止中は catalog から消えていた。WS/gRPC の購読経路にはこのフィルタが無く、値は届くのに catalog からは発見できない、という不整合があった（#332 の検討中に発覚）。

### 変更（2026-09-14 オーナー決定）

- `value_source` に新ラベル `computed` を追加。computed タグの既定は `computed`（wire 追加 - 既存クライアントは未知値として扱えること、`banto-tagclient` の `ValueSource::Unknown` は維持）。`derived_simulation` は「全 PLC シミュレーション運転中、または式が参照する入力タグのいずれかが実際にシミュレーション中（PLC タグの `effective_simulation == true`）」のときだけの**情報ラベル**に変更 - もう抑止フィルタの対象ではない。
- API キー経由でも catalog（`GET /api/v1/tags`）は収集状態を問わず常に全タグを返すようにした。`api_key_external_output_allowed` を撤去。
- `banto-tagclient` の `ValueSource` に `Computed`（`"computed"`）・`Db`（`"db"`、外部 DB 連携 2026-09-06 決定由来の既存ギャップ）を追加。

### 変更（2026-09-15 オーナー決定「外部出力を PLC への出力と勘違いしていた」で追補）

- **外部への読み取り出力（REST の `/api/v1/values` 系・WS・gRPC・MQTT）はシミュレーションで一切ゲートしないよう統一**。全 PLC シミュレーション運転中でも catalog・値読み取り・購読・publish を無条件で配信し、呼び出し側は `value_source`/`collection_mode` で判別する。
  - REST: `/api/v1/values`（一括）・`/api/v1/values/{tag}`・read-now の run 単位 503 `simulation_output_disabled` ゲートを撤去。
  - WS（`stream.rs`）: `handle_subscribe` の `RunMode::AllSimulation` 拒否、および tick/`runtime_rx.changed()` での「AllSimulation 突入時に外部購読を能動切断する」分岐を撤去。
  - gRPC（`grpc.rs`）: `simulation_output_disabled`/`simulation_output_disabled_status` ゲートと、テスト出力ストリームの自動終了ロジックを撤去。`StreamValuesRequest.test_output` は wire 互換のため受け付けるが無視する（**wire 変更なし、意味論のみ変更** - proto コメントに deprecated と明記）。
  - MQTT（`mqtt.rs`）: `eval_target` の「AllSimulation 中は test_output が有効なときだけ publish」ゲートを撤去し、run mode によらず通常トピックへ publish する。テスト出力専用トピック（`{prefix}/test/{run_id}/...`）・`TestOutputPayload`・`PublishTarget::Test` は撤去した。
  - 書き込み経路（`POST /api/v1/values/{tag}`・gRPC `WriteValue`・MCP）の simulation 判定は変更していない - 今回の決定は読み取り出力のみが対象。
- `test_output`（T15-3）の制御プレーン自体（`TestOutputControl`、`POST /api/test-output/{enable,disable}`、`GET /api/v1/status` の `test_output` 表示、UI トグル）は今回は残すが、どの出力経路も参照しなくなったため **deprecated**（効果なし）。撤去は後続 issue で行う。
- **MQTT ペイロードに `value_source` を追加**（JSON への追加フィールド、既存購読者は無視可）。`value_source_for_tag`/`effective_simulation_for_tag` を `crate::value_source`（`apps/banto-hub/core/src/value_source.rs`）へ共有モジュール化し、REST と MQTT の両方から同じ判定を使う。

### 既知の制限（アルファ）

alpha.9 と同じ。

## v0.2.0-alpha.9 — 2026-09-14（アルファ）

構成変更（CRUD）が実行構成へ届くまでの契約の変更。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 変更

- **試運転中は接続・グループ・タグの CRUD を収集中でも即時・無停止で反映し、ロックダウン後のみ pending queue + 明示適用にする**（#341、オーナー決定 2026-09-09 / 2026-09-14）。試運転は配線の誤りを直しながらタグを足す工程で、変更のたびに収集停止・適用・再開を挟む契約は工程と噛み合わないため。ロックダウン後は「構成凍結」の意図どおり queue + 明示適用のワンクッションを必ず挟む。

  | 状態                     | CRUD の受付                  | 実行構成への反映                                                 |
  | ------------------------ | ---------------------------- | ---------------------------------------------------------------- |
  | 試運転（未ロックダウン） | 収集中でもそのまま受け付ける | preflight 合格後に即時・無停止反映（pending queue を経由しない） |
  | ロックダウン済み         | pending queue へ保存（202）  | 明示適用したときのみ反映。**適用も無停止**                       |
  - 受付側の判定を `rest::registry_change_should_queue`（REST 12 箇所・MCP 9 箇所が共有）に集約。条件は「収集中 かつ ロックダウン済み」のときだけ queue。収集中を一律 409 `collection_edit_locked` にしていた `require_collection_stopped` は撤去した。
  - 反映側は `CollectionController::commit_catalog_and_apply_live` に一本化。catalog/演算 plan/DB Source plan/`configured_revision` をコミットし、収集が `Running` のときだけ `CollectorManager::apply_run(現在の run mode)` で実行構成まで無停止更新する（T7 の `apply_config` による接続単位の部分再構成。run mode のオーバーライドを尊重するので `AllSimulation` 運転中に実機へダイヤルし直すことはない）。`start`/`stop` と同じ `transition` ロックで直列化する。
  - `POST /api/pending-changes/{id}/apply` の収集停止要求（409 `collection_edit_locked`）を撤廃。適用しても収集は `Running` のまま、run mode も変わらない。
  - DB へはコミットできたが実行構成へ反映できなかった場合、200 + 警告ではなく `500 live_reconfigure_failed` を返す（走行中の収集は元の構成のまま無傷。理由は `GET /api/status` の `lastConfigError` にも残る）。
  - 管理 UI: タグ画面の表編集モードを「停止中、または試運転中」に緩和。状態ページに構成変更がいつ反映されるかの注記を追加。
  - 互換ルーター専用だった `legacy_live_reconfigure`（pre-T14-3 の live apply opt-in）は、この新経路に置き換わったため撤去した。
  - **`POST /api/collection/reapply`（admin）を追加**。反映だけが失敗した後の回復用に、最新の DB 内容を catalog と実行構成へ適用し直す（収集 `Running` なら無停止、`Stopped` なら catalog のみ）。収集のライフサイクル（start/stop/mode）には触らない冪等な操作で、`live_reconfigure_failed` のエラー文言からも案内する。MCP には追加していない。
  - catalog へ反映する registry snapshot は、呼び出し元のトランザクション内のものではなく `transition` ロック取得後に読み直した最新のものを使う（並行 CRUD で catalog だけが古くなる窓を閉じる）。呼び出し元の in-tx snapshot は保存前検証（preflight）専用。保存前検証には DB Source の計画検証も追加し、「保存成功 ＝ 実行可能」の保証を catalog・演算・DB Source の3つに揃えた。
  - `CollectorManager::apply_run` は collector 側の適用に失敗したとき、broker セッション集合を直前に適用成功した構成へ戻す（ベストエフォート。収集開始の失敗時にも効く）。catalog / 演算 / DB Source の検証失敗も `last_config_error` に残すようにした。
  - 未適用キューの適用が「DB は成功・実行構成への反映だけ失敗」で終わった場合、`result: "failed"` の監査行を残す（行自体は二重適用を防ぐため `applied` のまま）。

### 修正

- **`banto_collect::Collector::apply_config` の旧 writer 退避が、新タスクの spawn より前で `?` 伝播していた**（#341 レビュー）。旧ファイルの最終 flush に失敗すると「writer は新・`self.config` は旧・追加/置換した接続のタスクが1本も立っていない」状態で `Err` が返り、呼び出し元は失敗と判断する一方で収集は何も行わなくなる。退避を spawn の後へ移し、失敗はログのみで `Ok` を返すようにした（失われうるのは旧ファイルの最後の未フラッシュ分だけ）。
- **`banto_collect::Collector::apply_config` で、唯一の接続が置き換えられたときに新しい writer が収集タスクへ届かない不具合**（#341 で発覚）。`watch::Sender::send` は受信者が 0 人だと値を更新せずに `Err` を返すが、置き換え対象タスクを join した直後のこの地点では受信者が 0 になりうる（`Collector` 自身は受信者を保持しない）。結果、既存グループにタグを1本足すと、新タスクは毎周期 2 値を append するのに writer のスキーマは 1 列のままで、その接続の**履歴書き込みが列数不一致で全滅**していた（現在値と live event は流れ続けるため「値は見えるのに履歴が残らない」症状）。`send_replace` に変更して常に配布する。#341 以前は本番から到達しない経路だったため表面化していなかった。

### 既知の制限（アルファ）

alpha.8 と同じ。

## v0.2.0-alpha.8 — 2026-09-14（アルファ）

書き込み受付（`write_enabled`）トグルの挙動変更のみ。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 変更

- **書き込み受付の既定を「可」に変更し、再起動・収集操作での自動無効化を撤回**（#340、オーナー決定 2026-09-09）。banto-hub はルールエンジンを持たないパススルーで自律再開の危険が無く、書き込み可否の実体は per-tag `writable`（既定 false）と API キーの `write` スコープが担うため、グローバルトグルは運用者が手で止める非常停止スイッチに徹することにした。
  - `write_control_state.enabled_persisted` の seed を `1`（可）に変更。プロセス起動時はこの永続値をそのままライブフラグへ復元する（従来は永続値を無視して常に無効から始まっていた）。
  - 既存 DB では、運用者が一度も enable/disable を操作していない未操作行（`last_changed_at IS NULL`）だけを新既定の「可」へ引き上げる。明示的に無効化した設定（`last_changed_at` あり）はそのまま保持される。
  - 収集の開始・停止・モード変更（`CollectionController::start`/`stop`/`set_mode`）はもはや書き込み受付を無効化しない（test_output の OFF 連動は変更なし）。
  - `GET /api/v1/status` の `write_was_enabled_before_restart` は互換のためフィールド名を維持し、意味を「起動時に永続テーブルから復元した値」に変更した。
  - **永続化失敗時の挙動も同時に見直した**: `enabled_persisted` が次回起動時のライブ値そのものになったため、`POST /api/write-control/enable|disable`（MCP `set_write_control` も同様）は永続化の失敗を握りつぶさず、REST は 500 `write_control_persist_failed`、MCP は `isError: true` を返すようにした。disable は先にライブフラグを落としてから永続化を試みる（fail-closed。失敗してもトグル自体は無効のまま）。enable は永続化に成功したときだけライブフラグを立てる（失敗時は無効のまま変えない）。

### 既知の制限（アルファ）

alpha.7 と同じ（実 DB 検証 S7 未実施、`admin` スコープ API キーはサーバー全権、サイドカーはループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提、OPC UA #201 / SQL Server / SLMP イベント PUSH #258 は未実装、`i64`/`u64` は 2^53 超で精度低下）。

## v0.2.0-alpha.7 — 2026-09-08（アルファ）

`v0.2.0-alpha.6` の不具合修正のみ。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 修正

- **1 対 1 接続しか受け付けない Modbus/TCP 機器で収集が一切成立しなかった**（#337）。オムロンの電力量モニタ＆ロガー KM-D1-ETN（マニュアル KANC-718B 12-1）のように**同時接続を 1 本しか許さない**機器で、全タグが Bad のまま値が一度も更新されない状態だった。
  - 原因は **Modbus 接続がソケットを 2 本張っていた**こと。#131 で Modbus の書き込み／ステータスが banto-broker のセッション経由になった一方、**収集読み取りだけは直結の `ModbusTcpClient` のまま**だったため、収集中は「broker セッション 1 本 + 収集用の直結 1 本」になっていた。実機を TCP プロキシで観測すると、先に張られた broker セッションが無通信のまま居座り、収集用の 2 本目が即切断され、以後 1 秒ごとに再接続 → 即切断を繰り返していた。
  - 「多くの Modbus TCP サーバは同時接続を許す」という #131 当時の前提は、許す機器に対しては正しかったが、**許さない機器では機能不全**になる。2026-09-08 オーナー決定として [docs/hub/tag-server-design.md](docs/hub/tag-server-design.md) §6-5 のトレードオフを覆し、**SLMP と同様に収集読み取りも broker セッションへ相乗り**させた。banto-broker は元々「read / write が 1 セッションを共有する」ことが存在理由であり、Modbus だけ直結だったのが例外だった。
  - **管理 UI の「接続テスト」ボタンも同様に修正**した。こちらは毎回新規に直接ダイヤルしていたため、1 対 1 機器では**収集が正常でも「失敗」と誤診断**していた。SLMP 側（実機 R08ENCPU の同じ性質への対策として実装済み）と同じく、既存の broker セッションがあれば再利用する。
  - **トレードオフ**: 収集読み取りと書き込みが 1 本のソケット上で直列化される。SLMP が以前からそうであるのと同じ性質で、長い書き込みが収集ティックを遅らせうる。
  - 併せて 2 件の潜在バグを修正した。broker セッションの起動に失敗した接続が「読み取りが broker 経由」として扱われ、シミュレータだけ抑止されて実機ホストへダイヤルしていた問題と、Modbus 接続のシミュレーション切り替えが収集タスクの再生成を引き起こさず古いセッションを指したままになる問題（T9-2 と同型、今回の変更で新たに到達可能になるもの）。

### 既知の制限（アルファ）

alpha.6 と同じ（実 DB 検証 S7 未実施、`admin` スコープ API キーはサーバー全権、サイドカーはループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提、OPC UA #201 / SQL Server / SLMP イベント PUSH #258 は未実装、`i64`/`u64` は 2^53 超で精度低下）。**KM-D1-ETN 実機での 64bit 読み取り確認は引き続き未実施。**

## v0.2.0-alpha.6 — 2026-09-08（アルファ）

`v0.2.0-alpha.5` の不具合修正のみ。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 修正

- **収集ポーリングが接続のワード順設定を無視し続けていた**（#334）。alpha.5（#325 / #333）で `banto-collect` の config ビルダーに `word_order` を通したが、**ポーリングタスクはその値を使っていなかった**。`task.rs` の `ClientSpec` が `ProtocolConfig` の手作業の部分コピーで `word_order` フィールドを持たず、`client_spec()` が値を捨て、`default_client_factory()` が `..ModbusTcpConfig::default()` / `..SlmpConfig::default()` でクライアントを組み直す際に既定値（Modbus = `HighLow` / SLMP = `LowHigh`）へ静かに戻っていた。
  - **alpha.5 では `wordOrder: "low_high"` の Modbus 接続の f32 / f64 収集値が壊れたままだった**（f32 の `85.0` を下位ワード先行で置くと `2.39e-41` になる）。read-on-demand は broker 経路で `ProtocolConfig` を直接読むため正しくデコードしており、**同一タグの値が経路によって食い違っていた**。オムロン KM-D1-ETN や KEYENCE TR-W550 のように `low_high` で公開する機器が該当する。
  - `ClientSpec` に `word_order` を追加し、`client_spec()` と `default_client_factory()` の Modbus / SLMP 両アームで明示的に受け渡す。Modbus 側は `..ModbusTcpConfig::default()` を削除して全フィールドを列挙したので、**今後フィールドが増えたらコンパイルエラーで気づける**。
  - 回帰テストとして、実シミュレータのソケットに対して同一のワイヤビット列を `low_high` 接続と `high_low` 接続の両方で収集し、値が期待どおり分かれることをエンドツーエンドで固定した（f64 を含む）。
  - **既存環境への影響は無い**: migration 0017 適用後の Modbus 接続は `high_low` で修正前のハードコード値と一致し、SLMP はレジストリ既定 `low_high` が `SlmpConfig::default()` と一致する。挙動が変わるのは**明示的に既定と異なるワード順を設定した接続**、つまりこれまで壊れていた接続だけ。banto-hub は SLMP に broker アダプタを使うため、このバグを踏むのは **Modbus のポーリングのみ**。

### 既知の制限（アルファ）

alpha.5 と同じ（実 DB 検証 S7 未実施、`admin` スコープ API キーはサーバー全権、サイドカーはループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提、OPC UA #201 / SQL Server / SLMP イベント PUSH #258 は未実装、`i64`/`u64` は 2^53 超で精度低下）。**KM-D1-ETN 実機での 64bit 読み取り確認は引き続き未実施。**

## v0.2.0-alpha.5 — 2026-09-08（アルファ）

機能追加 1 件（Modbus の 64bit データ型）と、その作業中に発見した既存バグの修正 1 件（Modbus のワード順）。配布物の構成・前提ランタイムは alpha.3 以降と同じ。

### 追加

- **Modbus のタグに 64bit データ型 `i64` / `u64` / `f64` を追加**（#325）。1 タグ = **4 レジスタ（64bit）**を占有する。オムロンの電力量モニタ＆ロガー KM-D1-ETN のように、全計測項目を 4 ワードの IEEE754 倍精度で公開する機種を **1 タグとして読める**ようになった（従来は `u16` × 4 本のタグに分けて、クライアント側で `f64::from_bits` で組み立てる回避策が必要だった）。
  - **Modbus 接続配下のタグ限定**。SLMP / 予約接続（calc・mem）/ DB 接続（postgres）配下では `dataType` のバリデーションエラーになる。強制は `collection_groups` → `plc_connections` を JOIN する配置チェックで行っており、SQL の `CHECK` 制約には入れていない（`tag_kind` の calc/mem/postgres 規則と同じ方式）。管理 UI のデータ型プルダウンも、収集グループの接続が Modbus のときだけ 64bit 型を出す。
  - ワード順は**接続の設定**に従う（`high_low` = 先頭レジスタが最上位ワード / `low_high` = 4 ワードの並びを反転）。KM-D1-ETN は `low_high`（メーカーマニュアル KANC-718B §12.5）。
  - **書き込みにも対応**。`i64`/`u64` は整数・範囲チェック、`f64` は有限性のみ（非整数値を受け付ける）。
  - 連番登録・構造体登録・オフセットコピーのアドレス自動増分、タグ CSV の入出力も 64bit 型（+4）に対応。
  - **既知の制限**: 値は従来どおり `f64` で運ばれるため、`i64` / `u64` は **2^53（9,007,199,254,740,992）を超える整数で精度が落ちる**。積算カウンタ用途ではこの上限に注意すること。
  - relay-wright の書き込みターゲット（`write_targets`）は 64bit 型を受け付けない（SLMP 前提の relay-wright 固有リソースのため）。

### 修正

- **Modbus 接続のワード順設定が収集経路で無視されていた**（#325 の作業中に発見した既存バグ）。`plc_connections.word_order`（migration 0010）について、次の 3 つが噛み合っていなかった。
  - 収集ポーリング（`banto-collect`）は列を読まず **HighLow 固定**で動いていた。
  - read-on-demand と書き込み（`banto-broker`）は列を読んでおり、列の既定 `'low_high'` がそのまま効いて **LowHigh** で動いていた。
  - 管理 UI の接続フォームはワード順を **SLMP 選択時しか表示していなかった**ので、Modbus 接続には事実上必ず `'low_high'` が保存されていた。

  結果、既定設定の Modbus 接続では**同じ `u32`/`f32` タグの値が、収集経路と即時読み取り／書き込み経路でワード反転して食い違って**いた。オーナー決定として **Modbus は `'high_low'`（Modbus/IEEE 慣習）に統一**した。収集経路が列を読むよう修正し、broker 側の解釈をそれに揃えている。

  - **更新時の注意**: `banto_tags::migrate`（Hub 起動時に自動実行）で、**既存の `modbus-tcp` 接続の `word_order` が一律 `'high_low'` に書き換わる**（migration 0017）。これは収集経路の現行動作と蓄積済み履歴データの解釈を変えないための「実態への同期」だが、**MCP や REST を直接叩いて Modbus 接続に明示的に `'low_high'` を設定していた場合、その設定は失われる**。更新後に設定し直すこと。
  - **管理 UI の接続フォームで Modbus でもワード順を選べる**ようにした。新規 Modbus 接続の既定は `'high_low'`、SLMP は従来どおり `'low_high'`。
  - 構成パッケージのインポートでも、`wordOrder` を持たない旧パッケージの Modbus 接続は `'high_low'` として読み込む（当時の実挙動に合わせるため）。

### 既知の制限（アルファ）

alpha.4 と同じ（実 DB 検証 S7 未実施、`admin` スコープ API キーはサーバー全権、サイドカーはループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提、OPC UA #201 / SQL Server / SLMP イベント PUSH #258 は未実装）。加えて上記の `i64`/`u64` の 2^53 精度制限、および **64bit 型の実機検証（KM-D1-ETN 実機での読み取り）は未実施**。

## v0.2.0-alpha.4 — 2026-09-08（アルファ）

`v0.2.0-alpha.3` の不具合修正のみ。配布物の構成・前提ランタイムは alpha.3 と同じ。

### 修正

- **サービス起動失敗時に `Stopped` を二重報告していた**（#330）。起動失敗パスの `return` が `runtime.block_on(async move { .. })` に渡した async ブロックからしか抜けず、`run_service_body` 末尾の `report_status(Stopped, Win32(0))` が必ず実行されていた。実機ではログに `サービス状態の報告に失敗しました: IO error in winapi call` が残っていた（alpha.3 の実機検証で発見、設計 §8.3）。
  - 2 回目の報告は**正常終了（`Win32(0)`）**なので、Win32 API 呼び出しが失敗してくれるおかげで #327 のサービス固有終了コード（プロファイルロック保持 = `2` / その他の `HubStartError` = `3` / tokio ランタイム構築失敗・`Configured` 収集の開始失敗 = `1`）が SCM に残っていたにすぎない。API の失敗頼みをやめ、`Stopped` を一度報告したら以降の報告を送らないゲートで明示的に止める。
  - 併せて、起動失敗で終わったときにログへ `Windows サービスを停止しました` を出さなくなった（起動できていないのに「停止しました」と出るのは誤解を招くため）。**このログ行を「サービスが終了した」の目印にしている運用があれば影響する**。正常な停止時には従来どおり出力される。

### 既知の制限（アルファ）

alpha.3 と同じ（実 DB 検証 S7 未実施、`admin` スコープ API キーはサーバー全権、サイドカーはループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提、OPC UA #201 / SQL Server / SLMP イベント PUSH #258 は未実装）。

## v0.2.0-alpha.3 — 2026-09-07（アルファ）

第 3 アルファ。`v0.2.0-alpha.2` 以降の 10 コミット分。**一体インストーラ（シェル・Hub・elev・サイドカー同梱）**を完成させ、**VC++ 再頒布可能パッケージの前提を排除**した。評価用であり、実 DB 検証（S7）・72h soak・実機サインオフ（#210）等のリリースゲートが未完了なのは alpha.2 と同じ。

### 一体インストーラ（[docs/hub/banto-hub-installer-design.md](docs/hub/banto-hub-installer-design.md)）

- **NSIS インストーラ 1 本に 4 exe を同梱**（#322、I1）: `banto-hub-shell.exe`（main）/ `banto-hub.exe` / `banto-hub-elev.exe` / `banto-hub-sink.exe` を `C:\Program Files\BantoHub\`（PerMachine）に配置。WebView2 は `EmbedBootstrapper`。PREINSTALL で稼働中のサービス（`BantoHubSink` → `BantoHub`）とシェルを停止し、POSTINSTALL で両サービスの登録・Operators への ACL 付与・ProgramData 作成・停止していたサービスの再開まで行う（**収集は勝手に始めない**方針は継続）。
- **サイドカー設定の探索順**（#321、I2）: `BANTO_HUB_SINK_CONFIG` → `%ProgramData%\BantoHub\` → exe 隣。`banto-hub-sink.toml.example` を同梱。
- **リリースビルドの一本化**（#323、I3）: `scripts/build-release.ps1` で UI ビルド → 4 exe → インストーラ生成 → リリース名へのリネームと `SHA256SUMS.txt` 生成までを 1 コマンドに。
- **Windows 実機検証**（#326、I4）: 新規インストール / 稼働中の上書き / Hub 単体インストーラからの更新 / アンインストールが設計どおり動くことを確認（設計 §8）。
- 追従修正: プロファイルロック保持中の `sc start BantoHub` が `START_PENDING` で固まる問題を即時失敗に変更（#327）。サイドカーのサービスログを `%ProgramData%` へ移し、silent インストール時のデスクトップショートカットを削除（#328）。

### VC++ ランタイム前提の排除（設計 §4.7、決定 11）

- MSVC 向けビルドで **C ランタイムと UCRT を静的リンク**（`.cargo/config.toml` の `+crt-static`）。4 exe から `VCRUNTIME140.dll` / `VCRUNTIME140_1.dll` / `api-ms-win-crt-*.dll` のインポートが消え、**Visual C++ 再頒布可能パッケージが入っていない PC でも動く**。
- 主目的は **exe 単体配布**を救うこと。インストーラ経由なら redist を同梱すれば済むが、単体 exe にはインストーラが無く、利用者（オフライン工場 PC を想定）が自力で導入する手段を持たない。
- 併せて Windows 8.1 / 7 での KB2999226（Universal CRT 更新）前提も消える。代償として vcruntime の更新は Windows Update ではなく再ビルド・再配布で届けることになる。サイズ増は 1 exe あたり +110〜145 KB。

### 配布物（Windows x86_64、ローカルビルド）

- `BantoHub_<ver>_x64-setup.exe` — NSIS インストーラ。**alpha.2 の「Hub 本体のみ」から変わり、シェル・Hub・elev・サイドカーの 4 exe を同梱**してサービス登録まで行う。
- `banto-hub-<ver>-windows-x86_64.exe` / `banto-hub-shell-<ver>-windows-x86_64.exe` / `banto-hub-elev-<ver>-windows-x86_64.exe` / `banto-hub-sink-<ver>-windows-x86_64.exe` — 単体配布（サービス化しない評価用途向け、決定 9 で継続）。
- `SHA256SUMS.txt`。
- **前提ランタイム**: VC++ 再頒布可能パッケージは不要。WebView2 のみ、未導入の PC ではインストーラが取得しに行く（単体 exe でシェルを使う場合は WebView2 が要る）。
- Tauri バンドル（`tauri.conf.json`）の版数は数値制約のため `0.2.0`（プレリリース識別子なし）。

### 既知の制限（アルファ）

- alpha.2 の既知の制限はそのまま残る（**外部 DB 連携の実 DB 検証 S7 未実施**、`admin` スコープ API キーはサーバー全権、サイドカーは DB パスワードを平文で受け取るためループバック運用前提、72h soak・実機サインオフ #210・性能ハーネス #211 未実施、通信は平文 + 閉域 LAN 前提）。
- 未実装: OPC UA Server（#201）、SQL Server（設計 §6-2、第 2 段）、SLMP イベント PUSH（#258）。

## v0.2.0-alpha.2 — 2026-09-07（アルファ）

第 2 アルファ。`v0.2.0-alpha.1` 以降の 36 コミット分。**外部 DB 連携（#228 DB Source / #229 DB Sink）を実装**し、**デスクトップシェル（Tauri）を配布物に含めた**。評価用であり、実 DB 検証（S7）・72h soak・実機サインオフ（#210）等のリリースゲートは未完了。

### 外部 DB 連携（[docs/hub/banto-hub-external-db-design.md](docs/hub/banto-hub-external-db-design.md)）

- **DB 接続**（`protocol = postgres`）: 既存の接続→グループ→タグの 3 階層に PostgreSQL 接続を追加。パスワードは応答に出さず `passwordSet` のみ、更新は省略で保持・空文字で消去。接続テスト（`SELECT version()`）と MCP `test_saved_connection`。
- **DB Source**（Hub 内）: グループの SQL（`querySql`、1 グループ = 1 SELECT）と `db` タグ（address = 結果列名、数値 / bool / 日時、読み取り専用）。describe + cast 方式で列型を吸収、Quality 変換（NULL / 0 行 / クエリ失敗 = Stale → 2 回で Bad / 接続断 = バックオフ）、収集の開始 / 停止に連動、task の異常終了は supervisor が再生成。UI（Drawer の SQL 入力・列名候補・ツリーの SQL バッジ・状態画面の dbSource 節）、CSV（`tagKind=db` を既存列で受理）、config パッケージ。
- **DB Sink**（別プロセスのサイドカー `apps/banto-hub-sink`）: Hub 側に sink group の設定（`/api/sink/groups`、pending queue に載らず即時適用）と `GET /api/sink/config`（`admin` + `read` の API キー、ループバック前提）/ `PUT /api/sink/status`。サイドカーは banto-tagclient SDK で購読し、long 形式（`ts, tag_id, external_name, value, quality`）へバッチ INSERT（上限付きキュー、at-least-once、1s→30s バックオフ、テーブル検査と推奨 DDL の表示、DDL は発行しない）。Windows サービス `BantoHubSink`（`install` / `grant-service-acl` は同梱の `banto-hub-elev` で Operators の ACE を付与）。UI（sink 画面・推奨 DDL・API キーのプリセット・状態画面の DB Sink 節）とデスクトップシェルの**サービス一覧**（Hub / Sink の SCM 状態と起動停止）。
- **MCP**: sink group 管理 5 ツールを追加し **計 37 ツール**（[docs/hub/banto-hub-mcp-reference.md](docs/hub/banto-hub-mcp-reference.md)）。
- **CI**: ubuntu の PostgreSQL サービスコンテナで Source / Sink の統合テストを常時実行。
- 検証手順: [docs/testing/external-db-test-2026-09.md](docs/testing/external-db-test-2026-09.md)（S3 の手動 smoke A-1〜A-14、S7 の B-1〜B-13）。

### その他

- Rust toolchain を 1.94.1 → **1.98.1** に更新（#294）。sysinfo 0.39、vite-plugin-svelte 7、eslint 10.9 ほか dependabot 8 件。
- banto-tagclient SDK（#123）は機能・実 Hub / LAN 検証・配布サイズ・`v0.1.0` 固定まで完了しクローズ。設計文書 §4.5 に実機で判明した挙動（on-change 配信・書き込み直後の旧値）を記録。
- `Cargo.lock` を版数に同期（#292）。sink group 更新の SQLite `database is locked` 競合を `BEGIN IMMEDIATE` で修正（#309）。

### 配布物（Windows x86_64、ローカルビルド）

- `banto-hub-<ver>-windows-x86_64.exe` — Hub 本体（UI 埋め込み）。
- `banto-hub-shell-<ver>-windows-x86_64.exe` — **デスクトップシェル（Tauri、UI 埋め込み）**。同じディレクトリに `banto-hub-elev.exe` を置く。
- `banto-hub-elev-<ver>-windows-x86_64.exe` — UAC ヘルパ。
- `banto-hub-sink-<ver>-windows-x86_64.exe` — DB Sink サイドカー。
- `BantoHub_<ver>_x64-setup.exe` — NSIS インストーラ（**Hub 本体のみ**。シェル / サイドカーは未同梱、T17 §2.3 のとおり）。
- `SHA256SUMS.txt`。
- Tauri バンドル（`tauri.conf.json`）の版数は数値制約のため `0.2.0`（プレリリース識別子なし）。

### 既知の制限（アルファ）

- **外部 DB 連携の実 DB 検証（S7、別マシン PostgreSQL・24h）は未実施**。シェルのサービス一覧からの Sink の起動停止も実サービス未検証。
- `admin` スコープの API キーはサーバー全権。サイドカーは DB パスワードを平文で受け取るため Hub と同一マシンのループバック運用が前提。
- 72h soak・実機サインオフ（#210）、Windows 実機往復・性能ハーネス（#211）は未実施。通信は平文 + 閉域 LAN 前提。
- 未実装: OPC UA Server（#201）、SQL Server（設計 §6-2、第 2 段）、SLMP イベント PUSH（#258）。

## v0.2.0-alpha.1 — 2026-09-06（アルファ）

初のアルファ評価版。**banto-hub（タグサーバー）**を中心に、MELSEC SLMP / Modbus TCP からの収集・書き込みと多様な外部インターフェースを、**実機検証済み**で提供する。**評価用**であり、72h soak・実機サインオフ（#210）等のリリースゲートは未完了。`v0.1.0`（2026-09-02、最初のリリースタグ）以降の 46 コミット分。

### banto-hub（タグサーバー）

- **収集**: MELSEC SLMP / Modbus TCP ドライバ（いずれも実機 R08ENCPU で検証済み）。broker 抽象化で read/write が1セッションを共有。
- **データ型**: i16 / u16 / i32 / u32 / f32 / bit、文字列（UTF-8 / Shift-JIS）、ワードデバイスのビット（`Dxxx.0`〜`.F`、16進）。
- **書き込み**: 単票・レシピ一括（原子的な事前ゲート＝1件 NG なら無書込）。安全ゲート（writable / スコープ / レート制限 / 値変換 / write-control）。
- **タグ登録 UX（T18）**: グリッド編集・TSV 貼付・連続登録・CSV 入出力・接続/グループ Drawer とツリー。
- **運転（T16/T17）**: デスクトップシェル＋Windows サービスモード、profile 排他、Desktop↔Service 切替。試運転モードとロックダウン（tag-server-design.md §5.6）。
- **UI/UX 群（T19、UX-30〜48）**。
- **外部インターフェース**: REST / WebSocket / MQTT / gRPC / **MCP**。
  - **MCP**: データ面（`list_tags` / `read_tag_values` / `read_tag_now` / `get_server_status` / `write_tag_value` / `write_recipe`）＋**構成補助（管理面）ツール**（接続 / グループ / タグ CRUD・設定 gRPC/MQTT/retention・収集 start/stop・write-control・API キー発行/失効・lock_down）＝**計 31 ツール**（T19 S5 / T20 / T21）。`admin` スコープ・全操作の監査（`origin=mcp`）・不可逆操作の `confirm` で保護。

### 実機検証（2026-09-06）

- **SLMP（R08ENCPU）**: 全データ型の read/write、文字列/レシピ/ビット、MCP 管理面での構築まで（実バグ0）。
- **Modbus TCP（port 502）**: 保持レジスタ/コイル write（FC5/6/16）・保持/コイル/入力 read を、MCP 管理面経由で構築して検証（#219、実バグ0）。

### 権限・安全

- role（viewer / editor / admin）と `require_editor` ゲート、admin 限定ルートの REST テストを整備（#231）。
- API キーのスコープ（`read` / `write:{tag}` / `admin`）と監査。

### 既知の制限（アルファ）

- **72h soak・実機サインオフ（#210）**、Windows 実機往復・性能ハーネス（#211）は未実施（リリースゲート）。
- 通信は v1 = **平文（HTTP / gRPC 平文）＋閉域 LAN 前提**。TLS は未対応。
- **`admin` スコープの API キーはサーバー全権に相当**（構成変更・別 admin キー発行・lock_down）。ロックダウン後も admin スコープで構成可（意図的緩和）。**配布は厳格に管理**すること。
- 未実装: OPC UA Server（#201）、外部DB連携（#228 / #229）、SLMP イベント PUSH（#258）。
- banto-tagclient SDK は実装途上（S4a まで実装、実 Hub/LAN 統合は今後、#123）。
- **GUI バンドル（Tauri / MSI installer）の版数は本タグでは未同期**。本アルファはソース＋hub バイナリの評価用で、配布物（installer）ビルドは別途。

### 関連ドキュメント

- 全体地図: [docs/README.md](docs/README.md)
- 設計の正: [docs/hub/tag-server-design.md](docs/hub/tag-server-design.md)
- 運用ガイド: [docs/hub/banto-hub-operations.md](docs/hub/banto-hub-operations.md)
- MCP インターフェース: [docs/hub/banto-hub-mcp-reference.md](docs/hub/banto-hub-mcp-reference.md)

## v0.1.0 — 2026-09-02

最初のリリースタグ（T0〜T18-6・H 系・banto-tagclient S4a 相当）。
