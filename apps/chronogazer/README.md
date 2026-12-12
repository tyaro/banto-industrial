# ChronoGazer

デジタル記録計（ペーパーレスレコーダのソフトウェア版）。PLC通信 + タグ
データ保存 + リアルタイム/ヒストリカル/ハイブリッドトレンド + 計器表示を
1台に統合する、banto-industrial 最初の製品アプリ（docs/plan.md §4）。
要件定義は
[../../docs/chronogazer/recorder-requirements.md](../../docs/chronogazer/recorder-requirements.md)。
banto テンプレート（Tauri + SvelteKit）由来。SvelteKit 3・TypeScript 6（banto v4.0.0 の admin-template に
追従、2026-10-05〜）。アプリ内の import は `#lib/...`（`package.json` の `imports`。`.ts` は `.js` を付けて
書く、`.svelte` はそのまま）で、SvelteKit の設定は `vite.config.ts` の `sveltekit({...})` にある
（`svelte.config.js` は無い）。ナビ・設定カテゴリの表の `path` は `AppPath`（存在しないルートは型エラー）、
URL にするときは `resolveAppPath()`（`src/lib/navigation.ts`）を通す。

## 現状

R1 の各画面（監視・ヒストリカル・日報・期間 CSV・表示グループ・自由トレンド）
が実データで動く。データの源は SLMP・Modbus・OPC UA の 3 ドライバで、Hub
なしの単体でも動く（Hub の値は Hub の OPC UA サーバー経由で読む。以前の Hub 経由の専用のつなぎは #1324 段 5 で消した。alpha.6 から上げるときは下の「alpha.6 から上げるとき」）。トレンドの設計は
[../../docs/chronogazer/trend-design.md](../../docs/chronogazer/trend-design.md)、
経緯と実機で確かめていない点は GitHub の Issue を参照。過去の実施計画は
[../../docs/archive/r1-plan.md](../../docs/archive/r1-plan.md)。

## 起動方法

デスクトップ（Tauri）:

```sh
pnpm --filter chronogazer tauri dev
```

**開発では `CHRONOGAZER_ROOT` を作業用のフォルダに向ける**（#392 B2-4b、2026-10-14〜）。デスクトップ版も
既定では `%ProgramData%\ChronoGazer\` を使うので、何も指定しないと `tauri dev` が本番と同じ場所に DB を作る
（下の「データの置き場所」）。絶対パスで指定する（例 PowerShell: `$env:CHRONOGAZER_ROOT = "D:\scratch\cg-dev"`、
Git Bash: `CHRONOGAZER_ROOT=/d/scratch/cg-dev pnpm --filter chronogazer tauri dev`）。

### データの置き場所（デスクトップ版、#392 B2-4b、2026-10-14〜）

デスクトップ版も `chronogazer-server`（下）と同じ**データのルート**を使う: 既定 `%ProgramData%\ChronoGazer\`、
環境変数 `CHRONOGAZER_ROOT`（**絶対パスだけ**。`.`・`..` を含むパスも断る）で変えられる。サービスと
デスクトップで DB が分かれると、同じ PLC を二重に読み、履歴も割れるため。

- ルートの下: DB `chronogazer.sqlite3`、時系列データ `data\history\`（`data.dir` の既定。v8 より前の版の既定は `data\`）、バックアップ
  `backups\chronogazer.sqlite3\`、監査の保留 `audit-spool\chronogazer.sqlite3\`。以前の版の Hub の API キーの置き場 `secrets\hub-keys\` は使わなくなった（#1324 段 5。残っていても読まない・消さない）。デスクトップ版は
  `run\endpoint.json` を書かない（`chronogazer-server` のもの）。
- **デスクトップのログ**（2026-10-24〜、オーナー決定「案 A」）: `logs\chronogazer-desktop-YYYY-MM-DD.log`。
  設定モードでこの PC の中で収集している間の**診断**（記録エンジン・収集などが標準エラー出力に
  出す行。書き込みの失敗・セッションの起動の失敗など）と、モードの切り替えの行が、各行に時刻
  `[YYYY-MM-DD HH:MM:SS]` を付けて入る。書くのは記録エンジンが動き始めてから、終了・運用モードへの切り替えで
  止めるまで（運用モードの間は `logs\` が読み取りだけなので書かない。運用モードの間の記録はサービスの
  `chronogazer-server-YYYY-MM-DD.log`）。古いファイルは `chronogazer-server` と同じ保持日数（`log.retention_days`、
  既定 30 日）で消える。デバッグビルドではコンソールにも同じ行が出る。ログを書けなくても収集は止めない。
- ルートが無ければ作る。そのときは継承しない ACL（SYSTEM・Administrators にフル、作った利用者に「変更」、
  Users なし）を付ける。**同じ PC の他の利用者はそのデータを使えない**（起動するとデータを使えない旨のエラーの窓が出る）。
  既にあるルートの ACL には触らない。ルートを使えない・作れないときは理由と「終了」だけの窓が出る。
- 同じルートを `chronogazer-server`（コンソール・サービス）が使っていると、デスクトップ版は起動せず
  「この PC で ChronoGazer のサービス（またはコンソール版）が同じデータを使っています」の窓を出す。
- 利用者ごとに残るもの: 自動ログインのパスワード（OS キーリング）、画面の状態（WebView のデータ、
  `%LOCALAPPDATA%\com.bantoworks.chronogazer\`）、トレイの初回の通知の既読の印
  （`%APPDATA%\com.bantoworks.chronogazer\tray-hint-shown`）、旧データの案内の既読の印
  （`%LOCALAPPDATA%\com.bantoworks.chronogazer\legacy-data-notice-shown`）。
- **以前の版のデータ**（`%APPDATA%\dev.tyaro.chronogazer\` の DB・時系列データ・バックアップ）は
  **使われない**。読まない・移さない・消さない。旧 DB が残っていれば、起動に成功した後に 1 回だけ
  （利用者ごと）「使われません。要らなければ手で削除してください」と案内する。アカウント・接続・タグ・
  設定は引き継がれないので、新しい DB で作り直し（banto v8 から初回セットアップは無い。管理者は下の起動の方法に従う）、Hub の値を記録するときは OPC UA でつなぎ直す（下の「OPC UA でつなぐ」。以前の版が OS キーリングに入れた Hub のキーも残るだけで使われない）。

LANモード（Tauri無し、REST + 静的配信のみのバイナリ。webkit2gtk が無い
コンテナ環境でも動く開発用サーバー。設定画面の LAN モードトグルが将来
呼び出すのと同じ経路のプレビュー用途）:

```sh
cargo run -p chronogazer-core --bin banto-serve
# 実フロントエンドを埋め込む場合は先に `pnpm --filter chronogazer build`
# を実行してから `--features embed-ui` を付けて起動する
```

`banto-serve` の既定は `PORT=8721` / `BANTO_BIND=0.0.0.0`（LAN 越しの
動作確認をしやすくするための開発用デフォルト。デスクトップ版 Tauri アプリ
の LAN モード既定は `127.0.0.1`）。`BANTO_DB`（既定
`./banto-dev.sqlite3`）・`BANTO_VIEWER_PUBLIC=1`（閲覧公開を ON で保存する。外しても OFF には戻らない）も
環境変数で指定できる（`core/src/bin/banto-serve.rs`）。banto v8 から初回セットアップと `BANTO_ALLOW_SETUP` は無い。
新しい DB はログインなしで始まり、`banto-serve create-admin --username <名前>`（パスワードは標準入力）で
管理者を作ってログイン必須に切り替える。

### 画面の無い本番用のエンジン `chronogazer-server`（2026-10-13〜、#392 B1-5）

`banto-serve`（開発・E2E 用）とは別の、本番用の headless host。コンソールで動かす形と、同じ exe を
Windows サービス `ChronoGazer` として動かす形（2026-10-15〜、#392 B3-2b。下の「Windows サービスとして
動かす」）がある。

```sh
cargo build -p chronogazer-core --bin chronogazer-server --features embed-ui
target\debug\chronogazer-server.exe        # Ctrl-C で停止
```

- **データ**: `%ProgramData%\ChronoGazer\`（無ければ作る）。環境変数 `CHRONOGAZER_ROOT` で変えられる
  （**絶対パスだけ**。相対パスは拒否して終了コード 3）。2026-10-14〜 デスクトップ版も同じルートを使う
  （上の「データの置き場所」。同時には動かせない）。以前の版のデスクトップ版の `%APPDATA%\dev.tyaro.chronogazer\`
  は読まない・移さない。配置は DB `chronogazer.sqlite3`、時系列データ `data\`、バックアップ `backups\`、
  ログ `logs\`、所在 `run\endpoint.json`（動いている間だけ）。
- **待ち受け**: `http://127.0.0.1:<port>/`（設定 `server.port`、既定 8721）は常に開く。LAN は設定
  `server.enabled` がデスクトップ版と同じ条件を満たすときだけ `server.bind` に足す（`0.0.0.0` なら 1 本）。
  ログインなしの入口（`POST /api/auth/grant/localDesktop`。banto v8 で `/api/auth/setup` は廃止）は要求ごとに決まる: 要求の送り元と `Host` の両方がこの PC
  （`127.0.0.1`・`localhost`・`[::1]`）のときだけ受け付け、LAN からの要求では閉じる（`0.0.0.0` で 1 本に
  まとめていても同じ。外のページからの DNS rebinding も防ぐ。#392 B2-1、2026-10-14）。この PC のブラウザで
  `http://127.0.0.1:<port>/` を開けばログインなしで入れる（LAN からは管理者の権限を得られない。試験 `no_login_gives_a_lan_peer_no_admin_rights`）。
- **この PC からの接続（ログインなし、#392 B2-1）**: 要求の送り元と `Host` の両方がこの PC のときだけ、`POST /api/auth/grant/localDesktop` でログインせずにセッションを受け取れる。最初の
  管理者を `chronogazer-server create-admin`（下の「最初の管理者」）で作るまでの間（新しい DB はログインなし）は
  管理者、作った後は設定 `auth.local_grant`（`off`・`viewer`・`editor`・`admin`、
  **既定 `off`**）の権限。受け取った記録は監査ログに `login`（`via: localGrant`、操作者 `localDesktop`）で残る。
  設定は管理者がこの PC から `PUT /api/settings/auth`（`{"localGrant":"viewer"}` など）で変える（LAN からは
  変えられない）。発行をやめる方向は
  すぐ効き（発行済みのセッションも切れる）、新しい権限で入れるのは**次の起動から**。LAN からの要求
  （`0.0.0.0` でまとめた待ち受けでも）・LAN 専用の待ち受けでは発行しない。同じ PC で reverse proxy の後ろに置くと、この確認は効かない。
- **LAN の公開設定（#392 B2-1）**: 管理者が `GET`/`PUT /api/settings/server`（`{enabled,bind,port,viewerPublic}`）
  で読み書きできる。`PUT` はこの PC からの要求だけ受け付け、LAN の待ち受けをその場で開け閉めする。ポートの
  変更と `0.0.0.0` への出し入れは保存だけして `restartRequired: true` を返す（次の起動から）。ログイン不要
  モードはデスクトップ版の画面の機能なので、REST では読むだけで変えられない。
- **ログ**: `logs\chronogazer-server-YYYY-MM-DD.log`（各行に時刻。標準エラー出力もここへ向け直し、
  コンソールにも同じものを出す）。保持は設定 `log.retention_days`（既定 30 日、`0` で無制限）。
- **止め方**: Ctrl-C（後始末は最大 15 秒）。コンソールのウィンドウを閉じたときも、通常は最終の書き出しと
  `collection_stopped` を残してから終わる（OS の猶予に合わせて最大 4 秒。例外は下の既知の制限）。ログオフでも終わる
  （サインアウトをまたいで動かすのは下の Windows サービス）。
- **終了コード**: 0 正常、1 後始末が時間内に終わらなかった・最終の書き出しに失敗、2 同じデータを
  別の ChronoGazer（デスクトップ版・`banto-serve` など）が使用中、3 その他の起動の失敗（理由と、
  手で行う対処をコンソールとログに出す。自動では何も直さない）。起動の途中で Ctrl-C・ウィンドウを閉じると、
  DB を開く・エンジンを始めるといった段の切れ目で起動を中止する（終了コード 3）。
- **既知の制限**（設計は [docs/chronogazer/chronogazer-service-design.md](../../docs/chronogazer/chronogazer-service-design.md) §4 の
  B1-5）: Ctrl-C の後始末が 4 秒を超えている最中にウィンドウを閉じる・ログオフすると、OS の猶予（約 5 秒）の
  ため最終の書き出しが切れうる。起動の直後（PLC に接続中）にウィンドウを閉じると、`collection_stopped` が
  残らないことがある（行は失わない）。コンソールの文字を選択して出力が止まっていると、コンソールへの写しだけ
  諦める（ログには残る）。`logs\` と DB は同じ PC の他の利用者から読める（サービス化の権限の整理まで）。
  管理者を `chronogazer-server create-admin` で作るまでの間は、同じ PC のプログラムがログインなしで管理者として入れる
  （デスクトップ版のログインなしと同じ範囲。ブラウザーで開いた外のページからは `Host` の確認で作れない）。

#### Windows サービスとして動かす（2026-10-15〜、#392 B3-2b）

同じ `chronogazer-server.exe` を Windows サービス `ChronoGazer`（表示名「ChronoGazer 記録エンジン」、
LocalSystem、手動開始）として登録する。サインアウトしても止まらず、OS のシャットダウンでは最終 flush と
`collection_stopped` を残してから止まる（PRESHUTDOWN、後始末は最大 24 秒）。登録はインストーラ（下の「インストーラ」、
B3-4）が行う。手で行うときは**管理者として実行した PowerShell**（★）から。Operators・ACL・自動開始まで含めて一度に
整えるなら、下の「昇格ヘルパー `chronogazer-elev`」の `service-install` を使う（`install` と同じ登録をしてから
続きを行う）。

1. **exe を `C:\Program Files\ChronoGazer\` に置いてから登録する**。LocalSystem のサービスは SYSTEM の権限で
   動くので、一般の利用者が書き換えられる場所（`target\`・ダウンロード・デスクトップなど）の exe を登録すると、
   その利用者が SYSTEM の権限でプログラムを動かせてしまう（Program Files の外なら `install` が警告する）。

   ```powershell
   pnpm --filter chronogazer build
   cargo build --release -p chronogazer-core --bin chronogazer-server --features embed-ui
   # ★
   New-Item -ItemType Directory -Force 'C:\Program Files\ChronoGazer'
   Copy-Item target\release\chronogazer-server.exe 'C:\Program Files\ChronoGazer\'
   ```

2. ★ 登録: `& 'C:\Program Files\ChronoGazer\chronogazer-server.exe' install`。データを使う利用者のアカウント
   （画面を使う人）でサインインして実行する。その利用者が**インストール利用者**として
   `HKLM\SYSTEM\CurrentControlSet\Services\ChronoGazer\Parameters\InstallUserSid` に記録され、データのルートと
   Hub の API キーの保存先の ACL に「変更」で入る（デスクトップ版とサービスで同じ Hub のキーを使える）。別の利用者に
   するときは `install --install-user-sid S-1-5-21-…`。データのルートが無ければ、ここでその利用者の ACL で作る
   （既にあれば触らない）。もう一度実行しても登録・記録は変えない（違う利用者を指定したときは警告だけ。変えるには
   `uninstall` してから `install`）。
3. ★ 開始・停止: `Start-Service ChronoGazer` / `Stop-Service ChronoGazer`（停止の後始末は最大 15 秒）。状態は
   `sc.exe query ChronoGazer`、ログは `<データ>\logs\chronogazer-server-YYYY-MM-DD.log`（コンソール版と同じ
   ファイル。サービスの行は「Windows サービス」「SCM の STOP」「PRESHUTDOWN」を含む）。動いている間は
   デスクトップ版の ChronoGazer を起動すると、プロセスの中でエンジンを動かさずにサービスの画面を開く。
4. ★ **最初の管理者**（banto v8）: 新しい DB はログインなしで始まり、その間はこの PC から誰でも管理者として
   入れる。サービスには画面・REST からログイン必須へ切り替える口が無いので、**サービスを止めて**
   `& 'C:\Program Files\ChronoGazer\chronogazer-server.exe' create-admin --username <名前> [--display-name <表示名>]`
   を実行する（`Stop-Service ChronoGazer` の後。動いている間は何も書かずに断る）。パスワードは端末なら非表示で
   2 回尋ね、パイプ・ファイルなら 1 行目を読む（Git Bash などの疑似端末では `< password.txt` で渡す）。管理者の
   作成と `auth.disabled=false` は 1 つのトランザクションで、監査ログに残る。予約されたリストアがあれば止まる。
   次の起動からこの PC からの接続は設定 `auth.local_grant`（既定 `off`）どおりになる（v7 と同じく `admin` にすれば
   開く）。ログインなしの間に画面で `localGrant` を保存しても、効くのはこの後から。
5. ★ 解除: `& 'C:\Program Files\ChronoGazer\chronogazer-server.exe' uninstall`（動いていれば止めてから解除。
   インストール利用者の記録も消える。**データは残す**）。

- **終了コード**（`sc.exe query ChronoGazer` の `SERVICE_EXIT_CODE`）: 0 正常、1 後始末が時間内に終わらなかった・
  最終の書き出しに失敗（**サービス本体の panic も 1**。ログの「サービス本体が予期せず panic しました」の行で
  見分ける）、2 同じデータをデスクトップ版・コンソール版が使用中（このときはログに何も書かない。イベント
  ビューアーの System に 7024。文面は当てにしない - 下記）、3 その他の起動の失敗。`install`・`uninstall` は失敗すると終了コード 1。
  `run-service` は SCM が呼ぶもので、手で実行すると案内を出して終了コード 1。
  イベントビューアーの 7024 の文面は、終了コードを Win32 のエラー番号として読んだもので当てにならない
  （2 は「指定されたファイルが見つかりません」、3 は「指定されたパスが見つかりません」と出る）。終了コードは
  `sc.exe query ChronoGazer` の `SERVICE_EXIT_CODE` と上の意味で読む。
- インストール利用者の記録が無い・壊れているときも起動するが、SYSTEM・Administrators だけの ACL で続け、
  デスクトップ版と Hub のキーを共有できない（ログに理由と対処が出る。`install` をやり直す）。
- `CHRONOGAZER_ROOT` でデータの場所を変えるなら、**マシン全体の環境変数**にする（サービスに個別に設定すると、
  デスクトップ版が別の場所を見てサービスにつながらない）。サービスは OS の起動時の環境を使うので、変えたら OS を
  再起動する。
- 手動開始なので OS を再起動しただけでは始まらない（自動開始は下の `chronogazer-elev autostart-enable`）。

#### 昇格ヘルパー `chronogazer-elev`（2026-10-16〜、#392 B3-3b）

`chronogazer-elev.exe` は、サービスまわりの管理者の操作を**固定の 7 つのアクション**だけで行う UAC 昇格
ヘルパー（実行すると UAC の昇格を求める）。`chronogazer-server.exe` と**同じフォルダ**
（`C:\Program Files\ChronoGazer\`）に置く。登録する exe はいつも隣の `chronogazer-server.exe` で、データの
場所はマシンの環境（マシン全体の `CHRONOGAZER_ROOT`、無ければ `%ProgramData%\ChronoGazer`）から決める
（実行した人の環境変数は見ない）。

```powershell
cargo build --release -p chronogazer-elev
# ★
Copy-Item target\release\chronogazer-elev.exe 'C:\Program Files\ChronoGazer\'
```

| アクション                                        | すること                                                                                                                                                                                                                                                                                                                                                                                                       |
| ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `service-install [--install-user-sid S-1-5-21-…]` | `chronogazer-server install` と同じ登録 → `setup-operators` → `grant-service-acl` → `grant-data-acl`（最初の失敗で止める。最後の `grant-data-acl` だけは、データのルートが使用中（サービスかデスクトップの記録エンジンが動いている）なら飛ばして警告 1 行で 0。止めてから `grant-data-acl` を実行する）。インストール利用者は指定した SID か実行した利用者（この PC の利用者のアカウントであることを確かめる） |
| `service-uninstall`                               | 登録を解除（Operators のグループとデータは残す）                                                                                                                                                                                                                                                                                                                                                               |
| `setup-operators`                                 | ローカルグループ `ChronoGazer Operators` を作り、記録したインストール利用者を足す（反映は次のサインインから）                                                                                                                                                                                                                                                                                                  |
| `grant-service-acl`                               | サービス `ChronoGazer` に `ChronoGazer Operators` の照会・開始・停止の権利を足す（設定の変更・削除・権限の変更は渡さない）                                                                                                                                                                                                                                                                                     |
| `grant-data-acl`                                  | データのルート・`secrets\` を「SYSTEM・Administrators にフル、インストール利用者に変更、親から継承しない」にする。ジャンクション・見知らぬ所有者のフォルダ、使用中（サービスかデスクトップの記録エンジンが動いている）は書き直さずに止める                                                                                                                                                                     |
| `autostart-enable` / `autostart-disable`          | 自動開始（遅延）にする / 手動開始に戻す                                                                                                                                                                                                                                                                                                                                                                        |

- **置き場所とデータの場所の制限**: `chronogazer-elev.exe` と `chronogazer-server.exe` が Program Files（x86 を含む）の
  中に無ければ、何もせずに終了コード 2。データの場所（マシン全体の `CHRONOGAZER_ROOT`）がドライブのルート・ネットワークの
  場所・`C:\Windows`・`C:\Program Files`・`C:\ProgramData` そのもの・`C:\Users` そのもの・`C:\Users\Public` などなら
  2（その下の専用のフォルダにする）。**`CHRONOGAZER_ROOT` は長い名前で書く**（`C:\PROGRA~1` のような
  8.3 の短い名前は、本当の場所と食い違うので断る。安全側）。`service-install` は、登録の前にデータのルートを
  （無ければ**まず SYSTEM・Administrators だけの DACL で**先に作って）確かめ、ジャンクションか見知らぬ利用者の
  持ち物なら、何も登録せずに 1（作ったフォルダが残るときはその旨を 1 行出す。利用者の「変更」は確かめが
  通ってから付く）。**無いデータのルート・`secrets\` は、確かめ済みの親のフォルダの中にだけ作る**（#642）:
  ルートの親のフォルダは**既にあること**（無ければ何も作らずに 2。既定の `%ProgramData%\ChronoGazer` では
  いつもある。`CHRONOGAZER_ROOT` を `D:\data\ChronoGazer` にするなら先に `D:\data` を作る）、ジャンクション・
  ネットワークの場所・`C:\Windows`・`C:\Program Files` などの中でないこと（なら何も作らずに 1）。親を確かめて
  から作るまでの間に親をジャンクションにすり替えられても、外にフォルダはできない。`autostart-enable` / `autostart-disable` は、登録されている実行ファイルが隣の
  `chronogazer-server.exe` と同じときだけ動く（違えば 1）。`grant-data-acl` は、データの中に利用者が
  Administrators を拒否したファイルがあると、それを触らず飛ばして 1 行出し、ほかは続ける（そのファイルは
  そのまま残る）。
- **終了コード**: 0 完了、1 失敗（書き直さずに止めたときも）、2 前提が無い（サービス未登録・インストール利用者の
  記録が無い・隣に `chronogazer-server.exe` が無い・無いデータのルートの親のフォルダが無いなど）、64 使い方の誤り。出力はどの行も `chronogazer-elev:` で始まる。
- **昇格のしかた**: 管理者の PowerShell（★）からそのまま実行するか、昇格していない PowerShell から
  `Start-Process 'C:\Program Files\ChronoGazer\chronogazer-elev.exe' -ArgumentList ... -Wait -PassThru`（UAC の
  確認が出る。出力は別の窓）。昇格していない窓から直接呼んだときは、呼び方によって「要求された操作には
  管理者特権が必要です」で何もせずに終わるか、UAC の確認を出す（どちらでも、確認なしに管理者の操作は行わない）。
- **別の管理者の資格情報で昇格する（一般の利用者の PC）ときは、自分の SID を渡す**:
  `service-install --install-user-sid ([System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value)`
  （昇格していない PowerShell で SID を取ってから渡す）。省くと、UAC で入力した管理者がインストール利用者に
  なる。直すには `service-uninstall` → `service-install --install-user-sid <自分の SID>`。
- `ChronoGazer Operators` のメンバーは、昇格せずに `sc.exe start ChronoGazer` / `sc.exe stop ChronoGazer` が
  できる（設定の変更はできない）。データのフォルダには Operators・Users の権利を付けないので、画面を使う人は
  インストール利用者にする。

#### インストーラ（2026-10-31〜、#392 B3-4）

`ChronoGazer_<version>_x64-setup.exe`（NSIS、全利用者向け = UAC で昇格、`C:\Program Files\ChronoGazer\`）が
シェル `chronogazer.exe`・記録エンジン `chronogazer-server.exe`・昇格ヘルパー `chronogazer-elev.exe` を同じ
フォルダに入れ、WebView2 が無い PC では取得し、`chronogazer-elev.exe service-install`（登録・Operators・
サービスの ACL・データの ACL。登録は手動開始）まで行う。作り方は `scripts/build-release-chronogazer.ps1`
（フロントエンド → 3 つの release ビルド → `apps/chronogazer/installer`（Hub と同じ xtask）→ `dist/chronogazer/<version>/`。
`SHA256SUMS.txt` はその実行で置いたファイルだけを載せ、残っているほかのファイルは警告する）。
Hub と同じリリースに載せるときは、一覧を `SHA256SUMS-chronogazer.txt` の名前で添付する（Hub の一覧は `SHA256SUMS-hub.txt`。
[docs/hub/banto-hub-operations.md](../../docs/hub/banto-hub-operations.md) §12）。
設計は [docs/chronogazer/chronogazer-service-design.md](../../docs/chronogazer/chronogazer-service-design.md) §3.3 と §4 の B3-4 の実装メモ。

- **上書きインストール**: 動いているシェルには `chronogazer.exe --quit-for-update` で正常終了を頼み（確認なしで
  最終 flush と `collection_stopped` を残して終わる）、プロセスが無くなるまで最大 90 秒待つ。超えても強制終了は
  せず、[再試行]（もう 90 秒）か [キャンセル]（インストールを中止。トレイの「終了」で閉じてからもう一度）を聞く。
  サービス `ChronoGazer` は動いていれば止め、入れ替えの後に**止めたときだけ**再開する（新規では起動しない。
  登録済みのサービスは作り直さないので、自動開始にしてあればそのまま）。既に入っていても「先にアンインストール
  してから入れる」は聞かず、同じ版・新しい版・古い版のどれでも**その場で上書き**する（旧い版のアンインストーラは
  走らせない。走らせるとサービスの登録が解除され、再開と自動開始が失われるため）。インストーラ自身がシェルを
  強制終了する道は無い（tauri-bundler の標準の強制終了は使わない）。
- **インストール先は既定の場所だけ（#972 のオーナーレビュー（2b9ad63））**: `C:\Program Files\ChronoGazer`
  （`$PROGRAMFILES64\ChronoGazer`）以外は、ディレクトリの頁や `/D=` で選んでも、何も変えずに案内して止まる（本当の
  置き場（`..` を畳み、ジャンクションを解いた実パス）が既定の場所の書いたとおりの形と等しいことを求める。既定の場所かその上の
  フォルダがジャンクションやリンクなら断る。#972 のオーナーレビュー（f9d858b））。Program Files の中の別のフォルダも不可: 一般の利用者が
  書けるサブフォルダを選べば、そこに置いた `chronogazer-server.exe` が LocalSystem のサービスとして登録されたうえで後から
  差し替えられるため。さらに、ファイルを置く前に `icacls` でインストール先の所有者を Administrators にし、明示の
  アクセス権を捨てて Program Files から継承するものだけに戻す（管理者が弱いアクセス権で先に作った
  `C:\Program Files\ChronoGazer` が残っていても exe を差し替えられないため。戻せなければファイルに触らずに止まる）。
  戻すのは**インストール先そのものと、その直下の普通のファイルだけ**（`icacls /T` の再帰は使わず、項目ごとに
  `/L` で）。直下にジャンクション・シンボリックリンク・サブフォルダがあれば、ファイルに触らずに案内して止まる
  （#972 のオーナーレビュー（fd7973e）: `/T` はリンク先を処理するので、一般の利用者が置いたリンクを通して
  インストール先の外のアクセス権を書き換えうる。インストーラはサブフォルダを作らないので、あれば
  ChronoGazer の物ではない。消すか、先にアンインストールしてからやり直す）。
  `chronogazer-elev` 側でのアクセス権の監査は Hub と合わせて別の Issue で検討する。
- **順番と失敗の扱い（#972 のオーナーレビュー）**: インストール先が既定の場所か・サービスと前回の
  インストールが同じフォルダか・シェルの終了待ち、の確かめは **WebView2 を入れる前**に済ませる（駄目なら、
  [キャンセル] なら、何も変えずに止まる）。サービスを止めても 30 秒で止まり切らなければ、さらに最大 60 秒待ち、止まり切れば続行する
  （入れ終えた後に再開する）。止まらない（停止を拒否された・まだ PENDING）ときは、ファイルに触らずに止まる。`service-install` の失敗と、止めたサービスの再開の失敗（`sc start` が通らない・30 秒で RUNNING に
  ならない・直後に止まる）は**インストールの失敗**として終わる（ファイルと登録は入っている。案内のとおり
  `sc start ChronoGazer` かシェルの「運用モード」で開始する。silent では終了コード 2）。ファイルの上書きで
  「使用中」になったときは再試行／中止だけで「無視」（そのファイルだけ飛ばす）は出ず、上書きに失敗した
  ファイルが 1 つでもあればインストールの失敗として終わる（旧い exe と新しい exe が混ざったまま成功にしない。
  #972 のオーナーレビュー 5 回目）。どちらも止めたサービスは戻す（各ファイルは丸ごと旧いか丸ごと新しいかの
  どちらかで壊れてはいない。もう一度インストーラを実行して揃える）。
- **アンインストール**: 同じ手順でシェルを終え、サービスを止め、3 つの exe が使用中でない（書込みで開ける）ことを確かめてから、ファイルを消す前に登録を解除する（使用中なら、または解除に失敗したら、サービスを再開してアンインストールを中止し、ファイルは消さない）。exe を消した後に残っているものがあれば、`uninstall.exe` と「アプリ」の登録を消す前に止め、`chronogazer-elev.exe` が残っていればサービスの登録を `service-install` で戻す（起動種別は手動に戻る）。戻せなければインストーラをもう一度実行して入れ直す（#972 のオーナーレビュー 5 回目）。**`%ProgramData%\ChronoGazer\`
  （DB・時系列データ・Hub のキー・ログ）は残す**。全部消すときは手で削除する。アンインストーラの「アプリの
  データを削除する」はこのフォルダに触らない（インストーラの識別子を `com.bantoworks.chronogazer-setup` にしてあるので、
  シェルの `%APPDATA%\com.bantoworks.chronogazer\` にも、以前の版の
  `%APPDATA%\dev.tyaro.chronogazer\` にも触らない）。
- **以前の版（利用者単位のインストール）が残っているとき**: インストーラの最初に案内が出る（消しはしない）。
  設定の「アプリ」から ChronoGazer のうち利用者単位の版をアンインストールする。その版のアンインストーラで
  「アプリのデータを削除する」にチェックを付けると `%APPDATA%\dev.tyaro.chronogazer\` の旧い DB も消える。
- **既知の制限（インストール利用者）**: インストーラの `service-install` には `--install-user-sid` を渡さない。
  **別の管理者の資格情報で UAC を通す（over-the-shoulder）と、インストール利用者はその管理者になる**（Hub と
  同じ制限）。画面を使う人をインストール利用者にするには、その人が管理者としてインストールするか、インストールの
  後に上の「昇格ヘルパー」の手順で `service-uninstall` → `service-install --install-user-sid <その人の SID>` を行う。
- 以前の版の案内は昇格したプロセスの HKCU を見るので、別の管理者の資格情報で UAC を通したときは出ない
  （その管理者の HKCU になる。害は無い）。
- インストーラは `firewall` の規則を作らない（LAN 公開を有効にしたときにシェル／サービスが行う）。

### 旧形式の DB で起動しないとき（2026-10-02〜）

DB スキーマを banto の admin-template と同じ形に整理した（2026-10-02）ため、それより
前の版で作った DB では起動を拒否し、「この DB は旧形式です。<パス> を削除
または退避して起動し直してください（アルファ版のため自動移行はありません）」を
出す（デスクトップ版はメインの画面の代わりにこの文と対処を書いた小さな窓を開き、
閉じると終了する。`banto-serve` は標準エラーに出して終了する。2026-10-02 オーナー決定: 既存の DB は壊してよい。
自動移行は作らない）。アプリを終了してから、そのパスの DB を（`-wal`・`-shm`・`-journal`
があれば一緒に）削除または別名へ退避し、起動し直す。新しい DB はアカウントも
接続・タグも空なので、作り直す（初回セットアップは無い。ログインなしで入るか `create-admin` で管理者を作る）。新しい DB は新しい世代になり、前の時系列データの保存先は残るが使わない
（印の無い・別の世代の保存先は書かずに止まり、起動時の窓で保存先を選び直す）。DB の場所はデスクトップ版が
データのルートの `chronogazer.sqlite3`（既定 `%ProgramData%\ChronoGazer\chronogazer.sqlite3`。
2026-10-14 より前の版は `%APPDATA%\dev.tyaro.chronogazer\chronogazer.sqlite3`）、`banto-serve` が
`BANTO_DB`（既定 `./banto-dev.sqlite3`）。

### 起動に失敗したとき（2026-10-12〜）

デスクトップ版は、起動に失敗しても落ちずにエラーの窓を出し、対処を選ばせる（#392、オーナー決定）。
**どの選択肢でも今の DB や記録は消さない**。

- 時系列データの保存先（`data.dir`）を読めない: 「保存先のフォルダを選び直す」（選んだ場所を設定に保存して起動を
  続ける）・「既定の場所に戻して起動する」（それまでの記録は元の場所に残るが画面からは見えなくなる。確認あり）・「終了」。
- 時系列データの保存先のフォルダに書き込めない（USB メモリやネットワークドライブが外れている・ドライブが無い・
  権限が無い。起動時に一時ファイルを書いて消して確かめる）: 「もう一度確かめる」（差し直す・権限を直すなどした後に
  同じ保存先でやり直す）・「保存先のフォルダを選び直す」・「既定の場所に戻して起動する」・「終了」。
- DB が壊れている・開けない: 「バックアップから戻す」（`backups\chronogazer.sqlite3\` の一覧から選ぶ。設定画面の
  リストアと同じ検査）・「新しく作り直す」（新しい世代の DB になる。前の時系列データのファイルは残るが使わず、保存先を選び直す）・「終了」。
  どちらも今の DB を `chronogazer.sqlite3.broken-<日時>`（`-wal`・`-shm`・`-journal` も同じ名前＋接尾辞）へ名前を変えて残す（確認あり）。
  他のソフトが DB を開いているなどで名前を変えられないときは、同じ窓に理由が出るので、閉じてから選び直す
  （権限・ロックで開けないときも「作り直す」は出るが、ロック中なら名前の変更が失敗するだけで何も消さない）。
  同じ DB を `banto-serve` や別の ChronoGazer が使用中なら、作り直す・戻すは何も変えずに理由を出す（先に止めてから選び直す）。
  バックアップを適用できなかったときは、元の DB を元の名前に戻して理由を出す（空の DB では起動しない）。
  同じ世代でも同じ時点ではない: 同じ DB の旧いバックアップを戻すと、同じ世代なので起動時のエラーは出ないが、
  戻したタグに今の保存先に残っている別のタグの値が混ざりうる。旧い設定だけを戻すなら今の保存先を消さずに
  退避して新しい空の保存先で収集を始め、履歴も使うなら DB と時系列データを同じ時点の組で戻す（詳しくは下の
  「アカウント・監査ログ・バックアップ」のバックアップの項）。
- 新しい版の ChronoGazer が使った DB、その他の失敗: 「終了」だけ（理由を出す。ファイルには触れない）。
- 既に起動中・旧形式の DB: 上の各節の窓（今までどおり）。

選んだ対処は監査ログに `startup_recovery` として残る（バックアップから戻したときは `restore_applied` も）。
起動に失敗した理由はデスクトップのログ（`logs\chronogazer-desktop-YYYY-MM-DD.log`）に残らないので、問い合わせには
窓の「詳しい理由」を控える。

### 1 つの DB につき 1 プロセス（2026-10-10〜）

デスクトップ版と `banto-serve` は、起動時に収集を自動開始するため、**同じ DB を同時に 2 つのプロセスで
開けない**（開くと 2 つの収集エンジンが同じ時系列ファイルに書き込んで壊れる）。DB を開く前に OS の排他
（Windows は名前付き mutex `Global\ChronoGazer.<DB パスのハッシュ>`、それ以外は DB の隣の
`<DB のファイル名>.instance.lock` への `flock`）を取り、取れなければ DB に触れずに終了する。
デスクトップ版は「ChronoGazer は既に起動しています」の小さな窓（閉じると終了。使っているのが
`chronogazer-server` のときは「この PC で ChronoGazer のサービス（またはコンソール版）が同じデータを使っています」）、`banto-serve` は標準エラーに
理由を出して非 0 で終了する。**DB が違えば同時に動かせる**（E2E が一時ディレクトリごとに `banto-serve` を
立てるのはこのため）。プロセスが落ちても OS が排他を返すので、ロックが残って起動できなくなることはない
（`.instance.lock` ファイルが残っていても無害）。別の DB は同時に動かせるが、**解決した `data.dir` が同じ**（相対でも絶対でも。同じフォルダに
置いた 2 つの DB で `data.dir` が既定のままだと、どちらも `<フォルダ>/data` になる）と二重書き込みは防げない。
DB ごとに専用のフォルダか `data.dir` を割り当てること。DB ファイルのパス自体がシンボリックリンク（壊れたリンクを含む）だと、ロックの単位と実際に開く DB がずれうるので起動を断る（実体のパスを指定する。親フォルダのリンクは可）。
ハードリンクの別名は検出しない。

デスクトップ版をもう一度起動したとき（同じログオンセッション）は、この排他より先に
`tauri-plugin-single-instance` が受け、既に動いている ChronoGazer のウィンドウを前に出して 2 つ目は
何もせずに終わる（2026-10-11〜、#392 A2）。上の「既に起動しています」の窓が出るのは、`banto-serve`・
`chronogazer-server` が同じ DB を使っているときや、別のログオンセッションから同じ DB を開こうとしたとき
（2026-10-14〜 DB は PC に 1 つの `%ProgramData%\ChronoGazer\` なので、別の利用者のデスクトップ版とも当たる）。

### ウィンドウを閉じても収集は続く（トレイ常駐、2026-10-11〜）

デスクトップ版のウィンドウの × は**アプリを終了せずにウィンドウを隠す**（#392 A2）。収集・
LAN アクセスはそのまま動き続け、アプリはタスクトレイに残る（初回だけ OS の通知で知らせる。既読の印は
`%APPDATA%\com.bantoworks.chronogazer\tray-hint-shown`。データのルートが変わった後もここのまま）。

- トレイのアイコンの**左クリック**か、右クリックのメニューの「開く」でウィンドウを戻す。メニューの 1 行目は
  収集の状態（2 秒ごとに読み直す）。
- アプリを終わらせるのはメニューの「**終了**」。収集中（開始中を含む）なら「収集を停止してから終了」の
  確認が出る。同意すると、従来の終了処理（LAN サーバー → 収集の停止と最終 flush・`collection_stopped`
  → DB）を 1 回だけ通してから終了する。停止に失敗した・5 秒以内に終わらなかったときは、
  その旨を出してから終了する（最後の値の一部が書き出されていない可能性がある）。
- Windows のシャットダウン・ログオフでも同じ終了処理を通す。
- banto-hub のデスクトップ版のトレイも同じ操作（左クリックでウィンドウを戻す、右クリックでメニュー）。
- **ログオン時の自動起動は無い**。アプリを起動しない限り収集しないのは従来どおり（UI から独立した
  サービスでの収集は #392 の B で扱う。画面の無いコンソール版は上の `chronogazer-server`）。

## 起動時の判定と「サーバーに接続できません」（2026-10-04〜）

画面を開いたとき、どの環境で動いているかを次の順で決める（banto v3.0.0 の
admin-template と同じ形。banto #286、`src/lib/banto/environment.ts`・
`startup.ts`・`setup.ts`）:

1. デスクトップ（Tauri）の窓なら、そのままデスクトップの経路。
2. `VITE_BANTO_DEMO=1` でビルドした画面は GitHub Pages のデモ。サーバーに問い合わせず、
   fetch・WebSocket をタブの中の模擬に差し替えてから、server の通常の provider で動く
   （`src/lib/demo/`、docs/demo-pages-design.md）。以前の demo（メモリ上の空データ・
   `admin`/`admin` のログイン・ほとんどの機能を断る）は無くした。
3. それ以外（LAN モードのブラウザ・`banto-serve`）は `GET /api/auth/check` に問い合わせる。
   - サーバーが答えれば実データの画面（server）。
   - **届かない**（サーバーが止まっている・タイムアウト 5 秒・逆プロキシの `502`/`503`、
     静的ホストや `vite dev` の `404`/`405`/`410` など）ときは、代わりの画面に落とさない。「起動中…」のまま 1.5 秒おきに 2 回まで
     自動で問い合わせ直し、それでも届かなければ「サーバーに接続できません」と
     「再接続」ボタンを出す。接続できるまで画面は開かない。

以前は届かないときも demo に落ち、LAN の画面が空のデータのまま戻らなかった。
サーバーを起動し直してから「再接続」を押すと、実データの画面に入る。

**保護画面を直接開いたとき（banto v3.0.1 の #321 で解消）**: `/`・`/monitor` などログインの
必要な画面を直接開いても、届かない間は「起動中…」→「サーバーに接続できません」＋「再接続」が
出る。ルートガード（`routes/(app)/+layout.ts`）は起動の判定を待たず（待つと SvelteKit が
最初の load の完了まで何も描かないため真っ白になっていた）、終わっていなければ起動待ちの印付きの
503 を投げて延期する（`startupGate.ts`）。ルートのレイアウトはその間エラー画面ではなくスプラッシュを
出し、起動の判定が終わってから `refreshAll()`（SvelteKit 3。以前の `invalidateAll()`）で同じ URL を
開き直す。やり直しはナビゲーションが終わってから始める（banto v4.0.0 の #326、
`navigationSettled.svelte.ts`。保護レイアウトの「セッションが変わったら load をやり直す」も同じ条件で待つ）。保護ルートの子の
`load` は `await parent()` してから provider に触れること（この順序がガードより前に子の load を
動かさない条件）。

## Hub の共通認証に参加する（Windows）

ChronoGazer 単体で使う場合は、今までどおり自前の認証を使える。共通認証では、同じ PC または別 PC の Hub が利用者とパスワードを管理し、ChronoGazer はログイン時に署名を確かめて自分のセッションを作る。機械用の API キーは ChronoGazer で管理する。

### 準備と参加

1. [Hub の発行元を準備](../banto-hub/README.md)し、ロックダウン後に管理者でログインする。既定サービスの TLS で `POST /api/identity/apps` に `{"aud":"cg:00112233aabbccdd","label":"ChronoGazer"}` のように登録する。宛先の末尾は設置先ごとに変える。管理 API には管理者のセッションと `X-Banto-Client` が必要。応答の `secret` はこのときだけ受け取れる。
2. デスクトップ版とサービスの両方を停止する。自前の認証のデータフォルダは保管する。**参加用には別の新しいフォルダを使う**。従来の設定、利用者、履歴、API キーは自動では移らない。データの置き場所の指定は上記の `CHRONOGAZER_ROOT` を参照。サービスとデスクトップで同じ記録を扱うときは同じ参加用フォルダを指定する。
3. サービス用は管理者が `chronogazer-server join-identity --aud cg:00112233aabbccdd --username owner` を実行する。デスクトップ用は利用する Windows ユーザーが `--desktop` を付けて実行する。別 PC の Hub を使うときは[指紋の照合手順](../../docs/common-auth/common-auth-design.md#別-pc-から参加する)に従い、接続先、発行元 ID、2 つの指紋を指定する。宛先と管理者名は登録した値に替える。標準入力の 1 行目はアプリの秘密、2 行目は Hub の管理者パスワード。どちらも引数や設定ファイルに書かない。
4. 利用する版を起動し、Hub の利用者でログインする。共通認証での平文 HTTP の待ち受けは、この PC のループバック IP に限る。LAN への公開はできない。

### 切り替えと復元

- デスクトップ版と `banto-serve` は実行ユーザーの Windows 資格情報マネージャー、サービス版と `chronogazer-server` のコンソール実行は `%ProgramData%\ChronoGazerIdentity` にアプリの秘密を保存する。同じ参加用 DB を両方から使う場合は、同じ接続先・照合情報・宛先・アプリの秘密でそれぞれ準備する。Hub のパスワードは保存しない。資格は DB のパスにも結び付くため、移動したときやアプリの秘密を更新したときは使う方式ごとに再度参加する。
- デスクトップ版でログイン必須の設定を保存するときは、その都度 Hub の管理者でログインできることを確認する。Hub に接続できなければ設定は変更されない。サービスの画面では従来どおり、この PC からの接続（`localGrant`）だけを変更できる。
- 参加中はアカウントの作成やパスワード変更を Hub で行う。個人設定とフリートレンドの所有者は発行元の利用者識別子で区別する。同じ利用者名で別のアカウントを作っても所有権は移らない。
- デスクトップ版の共通認証ログインも、banto v13 の共通処理が監査ログに `origin=rest` と記録する。この値だけではブラウザとデスクトップ版のログインを区別できない。
- 自前の認証と参加用の DB は相互に復元できない。参加用のバックアップにはアプリの秘密が含まれない。復元には参加先と資格が一致する必要がある。
- 起動・復元前に設定 DB の認証方式を確認する。空でない WAL またはジャーナルが残っているときは、元のファイルを変更しないよう、一時フォルダに保護した写しを作って調べる。設定 DB と WAL・ジャーナルの合計が 256 MiB を超える場合は検査を中止する。時系列データはこの上限に含まれない。
- 自前に戻すときは両方を停止し、参加用のフォルダで `chronogazer-server leave-identity`（デスクトップ用は `--desktop` 付き）を実行してから、元の自前のフォルダを選び直す。離脱すると両方の起動方式で参加を無効にし、指定した側の保存先から資格を削除する。使い終わった資格は Hub でも失効させる。離脱した DB を再利用するには、同じ発行元と宛先で参加し直す。
- 両方に資格を保存した場合は、同じ参加用フォルダで `leave-identity` を `--desktop` あり・なしでそれぞれ実行する。資格の削除に失敗した場合も、無効化済みと表示されたら、離脱状態のまま同じコマンドで削除を再試行できる。

## 自前のログインとセッション

ログイン（デスクトップの窓・LAN モードのブラウザ、「ログインしたままにする」
を含む）は、操作のたびにアカウントと照合される（banto v1.7.0 #204、
2026-09-24 追従）。ユーザーの削除・降格・パスワードの変更やリセットをすると、
そのアカウントのほかの端末・ほかの窓のセッションは次の操作で切れてログイン
画面に戻る。自分でパスワードを変更した画面のセッションは続く。照合中に DB が
応答しないときは、セッションを残したままその操作だけが失敗する（ログイン
画面には移らず、再試行できる）。

「ログイン不要モード」（設定の「セキュリティ」）の合成セッションは、モードが
ON の間だけ有効で、OFF にするとその場でセッションが終わりログイン画面に
なる（banto v2.0.0）。ON にすると、ログイン中のアカウントのセッションはその場で
合成セッション（設定した役割）に置き換わる。合成セッションからはパスワードを
変更できない。

別の窓・タブで別のユーザーがログインすると、開いている画面はそのユーザーで
開き直され、その旨が通知される（banto v2.0.0 の SessionController。ログアウトで
ログイン画面へ移れなかったときも通知する）。

## アカウント・監査ログ・バックアップ（banto のもの、2026-10-04〜）

アカウント（`users`）・設定（`settings`）・監査ログ（`audit_log`）・バックアップの
サービスと、その REST の口（`/api/auth/*`・`/api/users/*`・`/api/audit-log/*`・
`/api/backups/*`・`/api/ui-settings/*`）は、banto の `banto-admin-services` と
`banto_server::routes` のものをそのまま使う（以前は admin-template からのコピーを
持っていた。独自実装は banto に寄せる、2026-10-01 オーナー方針）。ChronoGazer 側に
残っているのは、固有の設定キー（`data.dir`・`retention.days`）の型付きの
読み書きと、収集・タグレジストリの口だけ（`core/src/settings.rs`・
`core/src/rest.rs`）。これで banto v2.1.0 の次の修正が入った:

- 初回セットアップは 1 つしか成功しない（同時に送っても管理者は 1 人。banto #277。banto v8 で初回セットアップ自体が廃止、管理者は `create-admin`）。
- 失敗したログインの監査ログのユーザー名は 32 文字までに切り詰める。トークン無し・
  無効なトークンのログアウトは監査ログに記録しない（banto #278）。
- バックアップとリストアの予約は DB ファイルごとのフォルダ
  `<DB のフォルダ>/backups/<DB ファイル名>/`（デスクトップ版は
  `%ProgramData%\ChronoGazer\backups\chronogazer.sqlite3\`。2026-10-14 より前の版は
  `%APPDATA%\dev.tyaro.chronogazer\backups\chronogazer.sqlite3\`）に置く（banto #280）。
  **それより前の版で作ったバックアップ**（`<DB のフォルダ>/backups/` 直下の
  `*.sqlite3`、`<DB のフォルダ>/restore-pending.sqlite3`）は一覧に出ず、自動では
  適用されない。起動時に標準エラーへ警告が出るだけで、移しも消しもしない
  （2026-10-04 オーナー決定: banto の既定どおり）。使いたいときは手で上のフォルダへ
  移す。
- **同じ世代でも同じ時点ではない**（banto v8 への追従、2026-11-25）: 時系列データの保存先の世代の印は
  「どの DB が作った保存先か」だけを見分け、同じ DB の「いつの時点か」は見分けない。同じ DB の**旧い
  設定のバックアップ**を戻すと、接続・グループ・タグの id の振り出しも戻るので、戻した後に作るタグに
  別のタグが使っていた id が付き、今の保存先に残っているそのタグの値が混ざりうる。同じ世代なので
  **起動時のエラーは出ない**（`core/src/store_generation.rs` の「限界」）。旧い設定だけを戻すときは、
  今の保存先のフォルダを消さずに別の場所へ退避し、新しい空の保存先で収集を始める。履歴も使い続けたい
  なら、DB と時系列データを同じ時点のものの組で戻す。

## DB に書けなかった監査の保留（#437、2026-10-10〜）

監査（`audit_log`）の書き込みは最大 3 秒で打ち切り、DB に書けない（表が壊れている・
ディスクが満杯・接続を握られて応答しない）ときは、監査を **DB ファイルの隣の
`audit-spool/<DB ファイル名>/`** に 1 件 1 ファイルで退避して、操作はそのまま成功させる
（banto v6.5.0 の監査の保留、banto ADR-0019。banto-hub と同じ仕組み）。デスクトップ版では
`%ProgramData%\ChronoGazer\audit-spool\chronogazer.sqlite3\`（2026-10-14 より前の版は
`%APPDATA%\dev.tyaro.chronogazer\audit-spool\chronogazer.sqlite3\`）、`banto-serve` では
`BANTO_DB` のフォルダ（既定 `./audit-spool/banto-dev.sqlite3/`）。**DB ファイルごとに
分ける**のは、同じフォルダの `a.sqlite3` と `b.sqlite3` が保留を共有すると、B の起動時の
流し込みが A の監査を B に入れて消すため（バックアップの `backups/<DB ファイル名>/` と
同じ分け方）。置き場所は時系列データの `data.dir` ではなく DB の隣
（`data.dir` は設定で動かせて、動かすと保留が取り残されるため）。DB が戻ると、
起動時・監査の書き込みの成功時・30 秒ごとに `audit_log` へ流し込む（`detail.spooled =
true`。時間切れの書き込みが遅れて完了しても、同じ `pending_id` で 1 行にまとまる）。

- 状態を読めなかったとき（DB が応答しないときなど）は「保留の状態を読めませんでした」と
  出す（0 件とは区別する）。溜まっている間（と、上限 10,000 件を超えて捨てた分・保留にも書けずに失った分が
  あるとき）、**監査ログ画面（admin）の上部に警告帯**が出る。同じ値は
  `GET /api/audit-log/spool`（admin、`pendingCount` / `pendingOldestTs` /
  `droppedCount` / `failedCount`）と Tauri の `audit_spool_status` で読める。
  `dropped` / `failed` はそのプロセスの起動後の累計。
- 保留ディレクトリを作れない・読めないときは、起動を止めずに保留なしで続け、標準
  エラー出力に警告を出す。ChronoGazer にはログファイルが無いので、banto-hub と違って
  警告行は標準エラー出力のまま（`with_log_sink` は付けていない）。
- 中身は監査の内容そのもの（`detail` を含む）。データディレクトリと同じ扱いで守る。

## LAN アクセスと閲覧公開（2026-10-04〜）

設定の「接続」で、デスクトップ版の組み込み Web サーバー（LAN アクセス）を有効に
できる（管理者のみ）。「保存して適用」は banto v2.1.0 の形（banto #287・#288・#294）:
新しいポートで待ち受けられることを確かめてから保存し、それから応答を始める。
**ポートが使用中などで失敗したときは何も保存せず、前の設定でサーバーを起こし直す**
（保存値と実際の稼働が食い違わない）。失敗も監査ログに `settings_change`（結果
`failed`、`saved: false`）として残り、画面はエラーを出して実際の状態を読み直す。

**閲覧公開**（「ログイン無しで LAN から閲覧を許可する」）を ON にすると、LAN の
ブラウザはログインせずに閲覧者（`viewer`）として監視・ヒストリカル・イベントを
見られる（2026-10-04 オーナー決定。同日の I2a で「画面に出さない」としたのを変更）。
ログイン画面にも「閲覧のみで続ける」が出る。書き込みや管理画面（記録・
ユーザー管理・監査ログ・設定）にはログインが要る（閲覧者のセッションのナビには
出さず、開こうとすると監視へ移る。読める API は viewer の権限のまま。この画面の絞り込みは
`(app)/+layout.ts` のガードが `url.pathname` と `resolveAppPath()` で解決した許可リストを比べて行う）。手元の
端末はログイン不要モード、LAN の相手には閲覧だけ、という使い方ができる:
「ログイン不要モード + LAN アクセス」は閲覧公開が ON のときだけ許され、起動時の
自動開始も同じ条件で判断する。閲覧公開を OFF にして適用すると、発行済みの
閲覧者のセッションはその場で切れる（ログインしているアカウントのセッションは
残る）。仕組みは banto の grant（ADR-0012・ADR-0017、`POST
/api/auth/grant/publicViewer`）。信頼できる LAN でのみ有効にすること。

組み込みサーバー（デスクトップ版の LAN アクセスと `banto-serve`）の応答には、
banto の**セキュリティヘッダー**（CSP・`X-Content-Type-Options: nosniff`・
`X-Frame-Options: DENY`・`Referrer-Policy: same-origin`。banto の
`with_security_headers`、#500）が付く。CSP は `connect-src 'self'` などで同一
オリジンの通信だけを許す（admin-template と同じ）。

デスクトップ版の窓（WebView）にも、同じ CSP に Tauri の IPC（`connect-src` の
`ipc: http://ipc.localhost`）を足したものを掛けている（`src-tauri/tauri.conf.json` の
`app.security.csp`、#505。admin-template と同じ）。2 つは揃えておくこと
（`src-tauri` のテスト `window_csp_is_the_served_csp_plus_tauri_ipc` が banto の応答の
CSP と突き合わせる）。Tauri はビルド時に HTML のインライン script のハッシュ（と
`<style>` の nonce）を CSP に足すので、`script-src` の `'unsafe-inline'` は実際には
効かない（インライン script は `app.html` の先頭のテーマ設定と SvelteKit の起動処理、
`static/legacy-db.html` の 1 つで、どれもハッシュで通る）。相手のサーバーへの接続（PLC・OPC UA）は Rust 側で
行うので、窓から直接つなぐことはない。**`tauri dev`（Vite の devUrl）では窓の
CSP は掛からない**（Tauri は自前のアセットの応答にだけ CSP を付ける）ので、CSP の
確認はリリース相当のビルド（`pnpm tauri build --no-bundle`、手早くは `--debug` も可）で
行う。

## alpha.6 から上げるとき（#1324 段 5）

v0.3.0-alpha.6 までの ChronoGazer には、Hub の REST・WebSocket から値を受ける専用のつなぎ
（「設定 > Hub接続」と「Hub から追加」）があった。**段 5（2026-12-05）で画面・API・MCP・DB の種別ごと消した**。互換の機能（付け替えの口・
起動の時の案内の画面）は無い。Hub の値は、次の「OPC UA でつなぐ」のとおり Hub の OPC UA サーバー経由で
読む。**アルファ版のため、移行の手当（自動の付け替え・手順書）はしない**（オーナー決定 2026-12-05）。

- 起動のときに migration が `hub` の接続と、その配下のタグ・収集グループ・秘密を消す。そのタグを指していた
  表示グループのペン・自由トレンドのペン・記録項目の設定、設定の `hub.record`・`hub.installation_id` も消える。
  記録済みの履歴ファイルは消さないが、その系列は画面から辿れなくなる。
- 旧い設定が要るなら、**新しい版のセットアップの前に** ChronoGazer を止めて DB と履歴の保存先を退避しておく（インストーラは上書きの前に動いていたサービスを再開するので、セットアップの途中で移行が始まる）。
- alpha.6 の ChronoGazer のために Hub で発行された API キーは Hub に残る。失効するのは **ChronoGazer 専用で、ほかで使っていないと確かめられたキーだけ**。共有のキー・手で採用したキーもあり、名前だけでは判別できないので、**判別できなければ失効しない**。
- 下の「OPC UA でつなぐ」で、Hub の OPC UA から記録項目を作り直す。

## OPC UA でつなぐ（#1324 段 4）

接続の種類に **OPC UA**（`opcua`）を選び、エンドポイント（例 `opc.tcp://127.0.0.1:4840/`）を入れる。
記録項目のアドレスには NodeId を入れる（`ns=2;s=...` か `nsu=<名前空間の URI>;s=...`）。`ns=` の番号は
相手のサーバーの再起動で変わることがあるので、`nsu=` を勧める。

- **平文・匿名だけ**（SecurityPolicy None・Anonymous）。値は暗号化されずに流れ、相手のサーバーが本物かも
  確かめない。接続の画面にもそう出る。暗号化・UserName は banto-opcua#54 の後（設計書 §5・§6 の段 7）。
- 記録できるのは**数値と bit だけ**。文字列の記録項目は理由つきで断る（トレンド・統計・帳票は数値が前提）。
- 品質: 相手が Uncertain を返すと「古い値（Stale）」として扱い、記録の行は値なし（null）にする。整数の型の
  記録項目に小数・範囲外の値が来たら、そのタグだけ不良（Bad）にする（黙って丸めない）。
- 記録の時刻は周期の時刻（この PC の時計）。相手の SourceTimestamp は記録に使わない。
- 読み方は接続ごとに選ぶ。**周期 Read**（既定）は収集の周期ごとにサーバーへ読みに行く。**購読**は値が変わったとき
  だけ届くので相手の負荷が小さい。どちらも記録は収集の周期ごとに 1 行で、購読では周期の間に何度変わっても最後の
  値を記録する。購読できる本数には相手のサーバーの上限がある（Hub の OPC UA は 1 つの接続で 1000 本まで。超えた分のタグは不良なので、多いときは接続を分ける）。購読を始めて
  最初の値が届くまで（Publish の間隔ほど）、タグは不良になる。
- 相手のサーバーが止まるとタグは不良になり、戻ると自動でつなぎ直す。

### 小さな現場の推奨の構成：PLC は Hub だけが読む

Hub と ChronoGazer の両方が同じ PLC へ SLMP・Modbus で直に読みに行くと、PLC の接続の数と負荷を食う
（同時接続の数には機種ごとの上限がある。下の「PLC 側の設定」の専用ポートの方針も参照）。Hub を置く現場では、
**PLC は Hub だけが読み、ChronoGazer は同じ PC の Hub の OPC UA サーバー（`opc.tcp://127.0.0.1:4840/`）から読む**
構成を勧める。

**Hub の OPC UA サーバーは既定で無効**なので、ChronoGazer に登録する前に Hub の側を整える。

1. Hub の管理画面の「設定 > 接続」の「OPC UA」で「OPC UA サーバーを有効にする」を入れて保存する（admin のみ）。
   同じ PC から読むなら Bind アドレスは既定の `127.0.0.1` のままにする（ループバックだけで待ち受ける）。
2. 見出しの横の状態が「待受中」になり、「エンドポイント:」に実際の URL が出るのを待つ（初回は 10 秒ほどかかることが
   ある）。ポートを既定の 4840 から変えていれば、その番号になる。
3. ChronoGazer の OPC UA の接続には、2 で出たエンドポイントをそのまま入れ、読み方は**購読**を選ぶ（Hub の負荷が
   小さい。Hub は 250 ミリ秒ごとに値を照合して通知するので、収集の周期を 250 ミリ秒より短くしても細かくはならない）。

- NodeId は Hub の管理画面の `/tags` の行のメニュー「OPC UA の NodeId をコピー」で写せる（admin のみ）。
  形は `nsu=urn:banto:opcua:tags;s=<接続名>.<グループ名>.<タグ名>`。Hub の設定で名前空間の URI を変えると、
  全部のタグが読めなくなる（`BadNodeIdUnknown`）。
- 記録項目の型は `f64` を勧める（Hub の値は工学値で、整数の型だと小数が来たときに不良になる）。
- Hub の OPC UA を LAN へ出して別の機械の ChronoGazer から読むのは、平文で流れることを受け入れた閉じた制御 LAN
  の中だけにする（暗号化は banto-opcua#54 の後）。
- Hub を置かない現場では、今までどおり ChronoGazer が SLMP・Modbus で直に読む。

設計は [../../docs/chronogazer/opcua-client-design.md](../../docs/chronogazer/opcua-client-design.md)（§4・§5・§8）。

## 収集グループの大きさの目安（2026-12-07〜）

記録は通常 1 日 1 つのファイル（収集の構成を変えるとその日の中でも連番のファイルに分かれる）に、収集グループごとの
表（1 行 = 1 時刻、1 列 = 1 タグ）で書く。このファイル（SQLite）から読むときは、**読むタグが少なくても、そのタグの
グループの表の幅（タグの数）にほぼ比例して重くなる**。締めた日の 2 段目（Parquet、列ごとの形）から読むときは、幅は
ほとんど効かない。

今どこから読むか（2026-12-08 時点）:

- **期間 CSV・トレンドの画面・日報**: 締めた日は 2 段目、締める前の日（今日〜翌日 1 時の締めまで）は SQLite。
  締める前の日は、幅の影響がそのまま効く。

**初期設定の目安: 1 つの収集グループの 1 日の値の数（タグの数 × 1 日の収集の回数）を約 900 万までにする。**
トレンドの 1 日分の読み出しを軽くするための目安で、現地の PC で実際の画面の速さを確かめて調整する。

| 収集の周期 | 1 グループのタグの数の目安             |
| ---------- | -------------------------------------- |
| 1 秒       | 100 まで                               |
| 5 秒       | 500 まで                               |
| 10 秒以上  | 1,000 まで（1 グループの上限は 1,999） |

- それより多いときは、同じ周期でも**設備・工程ごとにグループを分ける**。1 つの画面（トレンドのペン・日報）で一緒に
  見るタグは、なるべく同じグループに入れる（ペンが多くのグループに散らばると、グループごとの読みの手間が足される）。
- 根拠（合成データでの計測。設計書 [historian-archive-design.md](../../docs/chronogazer/historian-archive-design.md)
  §12 の 4）: Core Ultra 7 155H で、1 秒周期・1 日分を SQLite から読む読み出しの部品（`TsQuery`）だけの時間は、
  100 タグの表から 16 タグの間引きで約 0.3〜0.4 秒、500 タグの表からだと約 2〜3 秒、500 タグ全部だと 50 秒を
  超えた。**日報・期間 CSV の応答全体、画面の描画、同時に来る要求は含まない**ので、画面全体が 1 秒に収まる保証では
  ない。産業用 PC はこれより遅いことがあるので、目安は余裕を見て半分ほどにしている。

## 記録の保持と退避からの復旧（2026-12-08〜、#1306 ⑤b）

締めた日の記録（`data.dir` の日付ごとの SQLite）は、翌日 1 時ごろの締める処理で `data.dir` の下の `archive\` へ
Parquet（2 段目）として書き出す。保持日数（`retention.days`、既定 90 日）を過ぎた SQLite は、2 段目に書き出して
24 時間以上たち、削除の巡回（起動時と日付が変わるたび）で書き出しを確かめ直せたものだけを、**消さずに
`data.dir` の下の `archive-evacuated\` へ移す**（同じドライブの中の改名）。移すのは、`-wal` の中身を書き戻した
本体のファイル 1 つだけで、名前の末尾に退避した時刻を付ける（`<元の名前>.evacuated-<数字>`。数字は 1970 年からの
ミリ秒）。この 1 つだけで整合した SQLite なので、末尾を外せばそのまま読める。**名前の時刻から 30 日を過ぎたら
退避からも消す**。同じ日をもう一度退避すると、別の時刻の名前で並び、それぞれ自分の時刻から数える。
書き出しを確かめられない日・#1416 より前の版で書いた古いファイルは移さずに残す（理由ごとの件数をログに出す）。
保持日数を無制限にすると、移す巡回も退避の掃除も回らない。

- **ディスクの使用量の目安**: `data.dir` には保持日数分の SQLite（書き出しの 24 時間の待ちの分を含む）、
  `archive-evacuated\` にはさらに **30 日分の SQLite**（1 日のファイルの大きさ × 30）、`archive\` には 2 段目の
  Parquet が溜まる（今は消さない）。保持日数 90 日なら、SQLite はおよそ 120 日分の場所を取る。
- 退避の中のファイルは、復旧のほかに触らない（掃除は名前の時刻で数える。名前を変えると、退避した名前として
  読めないファイルとして消さずに残り、ログに件数が出る）。

### 退避からの復旧

2 段目の成果物（Parquet）が後から壊れた・欠けた日は、トレンド・日報・期間 CSV がその日を読めない（日報・期間 CSV は
誤りの応答）。その日の SQLite が退避に残っていれば、次の順で戻す。

1. **サービス（運用モード）またはデスクトップ版を止める**。止めると、収集・締める処理・削除（退避へ移す巡回と
   退避の掃除）が止まる。作業の間に収集や削除が動かないように、戻し終えて確かめるまで起動しない。
2. **退避から該当の SQLite を元の置き場へ戻す**: `archive-evacuated\<YYYYMMDD-NNN>.sqlite3.evacuated-<数字>` を
   `data.dir` へ移し、**名前の末尾 `.evacuated-<数字>` を外して** `<YYYYMMDD-NNN>.sqlite3` にする。同じ日の退避が
   複数あれば、数字のいちばん大きい（新しい）ものを戻す。移しても写してもよい（写したときは退避に残った写しを
   掃除がその時刻から 30 日で消す。次に保持期間を過ぎて退避するときは新しい時刻の名前になるので、同じ名前で
   衝突しない）。戻すのは本体のファイル 1 つだけでよい（`-wal` は無い）。
3. **成果物が同じ大きさのまま壊れている場合**は、その世代の印（`archive\YYYY\MM\` の `<YYYYMMDD-NNN>.<id>.g<世代>.manifest.json`）
   と、同じ世代の成果物の Parquet をまとめて `data.dir` の外の別の場所へ退避する（印だけを消すと、同じ世代の
   名前で書こうとして衝突しうる。設計書 [historian-archive-design.md](../../docs/chronogazer/historian-archive-design.md) §8）。
   成果物が欠けているだけなら、この手順は要らない。
4. **起動して、読み出しが戻ったことを確かめる**: その日のトレンド・日報・期間 CSV が読めること（戻した SQLite から読む）。
5. **次の締める巡回（翌日 1 時ごろ・起動時）で書き出し直される**。書き出し直した世代から 24 時間たつと、保持期間を
   過ぎた SQLite はまた退避へ移る。

**退避へ移してから 30 日を過ぎた日は、退避からも消えているので戻せない**（2 段目から読めないまま）。長く残したい
ときは、30 日のうちに `archive-evacuated\` の SQLite を別の場所へ写しておく。

## PLC 側の設定（SLMP、三菱 iQ-R）

ChronoGazer は接続ごとに SLMP の 1 ポートへ TCP でつなぐ。2026-10-09 の実機の確認（R08ENCPU）で、LAN ケーブルを
抜いたあとの復旧に約 11 分かかった。原因は PLC 側の設定なので、立ち上げの担当者が次を確かめる。

- **ポートは接続ごとに分ける**: 検証機（R08ENCPU、Ethernet 部（形名 RJ71EN71）・FW 86）では、3101 は再接続を拒否し、3102 は
  受け付けた（観察した事実）。三菱電機の FW 更新履歴では、R08ENCPU のネットワーク部 78 以降で同じ TCP ポート番号に複数の
  SLMP 機器をつなげるようになっている。ただし検証機は FW 86（78 以降）でも同じポートへの再接続を拒否したので、同じポートで複数接続を受けるかは FW の版だけでなく設定にもよる。FW の版と設定は立ち上げで確かめる。
  **方針（2026-10-09 オーナー決定）: FW が同じポートでの複数接続を許していても、記録計（ChronoGazer）や SCADA は
  ほかのシステム（タッチパネル・ほかのアプリなど）と同じポートで接続しない（専用のポートを割り当てる）。** ChronoGazer の接続ごとに別のポートを割り当て、タッチパネルや他のアプリとも分ける。
- **生存確認（KeepAlive）を有効にする**: GX Works3 の Ethernet 構成で、使う SLMP ポートの「生存確認」を KeepAlive にする。
  無効だと、ケーブルの抜けなどで切れたセッションを PLC がいつまでも持ち続け、そのポートが復旧しない。
- **ポートが空くまでの時間**（PLC が古いセッションを持ち続けるときの話）: ケーブルを抜く・スイッチが落ちるなどすると、
  PC 側は TCP 接続を切るが、検証機の PLC は古いセッションを持ち、同じポートへの再接続を拒否した。CPU パラメータの「データ交信用のタイマ設定」の「相手先 生存確認開始間隔タイマ」
  （検証機は 600 秒）の間は何も確かめず、その後「生存確認間隔タイマ」（10 秒）×「再送回数」（3 回）で切る。検証機では
  約 600 + 10×3 秒 ≈ 10.5 分、ポートが占有されたままだった。ChronoGazer の再接続の待ちは上限 30 秒なので、ポートが空いてから
  30 秒以内につながる。
- **短縮の目安**: PLC が古いセッションを持ち続ける構成で、断線からの復旧を早めたい現場では、開始間隔タイマを 30〜60 秒程度に短くすることを勧める。ただし、
  生存確認の通信が増えること、負荷の高いネットワークで誤って切断するおそれがあることとの兼ね合いなので、値は立ち上げの担当者が決める。
- **見分け方**: PLC に届いていて、ChronoGazer が「通信エラー」のまま接続が「再接続中」で戻らず、別のポートなら受けるときは、
  この占有が疑わしい。生存確認のタイマが切れるまで待つか、PLC 側でそのポートを再起動（Ethernet ポートの再初期化）する。

## 関連ドキュメント

- 要件定義: [../../docs/chronogazer/recorder-requirements.md](../../docs/chronogazer/recorder-requirements.md)
- 実施計画（R1-A〜R1-D）: [../../docs/archive/r1-plan.md](../../docs/archive/r1-plan.md)
- 全体計画（R系マイルストーン）: [../../docs/plan.md](../../docs/plan.md) §4
