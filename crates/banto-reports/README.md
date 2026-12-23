# banto-reports

ChronoGazer と SCADA Host が Rust から使う、日報・月報・年報の処理です。ChronoGazer はこのクレートを使用しています。SCADA Host への接続と受入は [#1209](https://github.com/tyaro/banto-industrial/issues/1209) で扱います。

## ホストが用意するもの

- 設定用の SQLite プール。ホストが外部キーを有効にし、`banto_tags::migrate` と帳票用の移行を済ませます。必要なスキーマは [ChronoGazer の移行](../../apps/chronogazer/core/migrations-sqlite) の 0111（積算設定）、0112（帳票定義）、0115（完成版と通知）、0116（Excel）、0117（印刷）、0119（1 日の始まり。版の行も要る）を参照してください。ホストごとの移行履歴を使います。クレートは起動時に DB を変更しません。
- 記録先の `DataPlace`、同じ場所のアーカイブを含む `TsQuery`、時計、日付の区切りを決める `LocalZone`、通知を記録する `EventStore`。タグの削除時は同じトランザクション内で `reports::referrers_on` を調べ、参照中のタグを保護します。
- 操作者の認証、権限確認、監査、画面と外部 API。DB 操作用の関数をそのまま外部に公開しないでください。手動完成にはホストで確認した操作者と権限を渡します。印刷設定、印刷待ちの取得、結果の登録は管理者操作です。

## 呼び出し順

以下は `banto_reports::reports` 以下の名前です。

1. `ReportService` で帳票を定義します。途中経過には `compute::{daily, monthly, yearly}` を使います。
2. 自動完成には `sweep::run` を起動し、ヒストリアンの締め処理が終わるたびに通知します。ファイル保存は別タスクの `finals::xlsx::run` が受け持ちます。どちらも同じ DB に対してホストごとに多重起動せず、停止を通知して終了を待ちます。
3. 完成版は `finals::actions::list` と `get` で読みます。Excel が必要なときは `finals::xlsx::download` に帳票 ID・種類・対象期間・版番号を渡すと、保存した表から生成したバイト列が得られます。
4. 自動印刷を使う場合は `print::configure` で設定し、`print::claim` で指定プリンターの初版を 1 件引き取ります。送信後に取得時のトークンを使って `print::finish` を呼びます。送信の成否が分からなくなっても自動再送しません。状態は `print::overview` で確認できます。

集計・欠測・再作成の仕様は[帳票設計](../../docs/chronogazer/report-design.md)、Windows 補助アプリの手順は[完成版の自動印刷](../../apps/chronogazer/README.md#完成版の自動印刷)を参照してください。
