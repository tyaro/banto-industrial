//! T17-2 スライス2（docs/hub/banto-hub-t17-design.md §3「T17-2」）: UAC 昇格
//! ヘルパー `banto-hub-elev.exe`。
//!
//! `apps/banto-hub/host/banto-hub-elev.manifest`（`build.rs`が
//! `embed_resource::compile_for`でこのバイナリにだけリンクする。
//! `Cargo.toml`の`[[bin]]`セクション参照）で
//! `requestedExecutionLevel level="requireAdministrator"`を埋め込んでいる
//! ため、実行するだけで OS が UAC 昇格プロンプトを出す（明示的な自己昇格
//! コードは書いていない。Windows ローダーが exe の埋め込みマニフェストを
//! 見て自動的に処理する）。
//!
//! ## CLI
//!
//! ```text
//! banto-hub-elev.exe <action> [args...]
//! ```
//!
//! `<action>`は[`banto_hub_core::service_elevated::ElevatedAction`]が定義
//! する固定の15種類のみ（`setup-operators`/`grant-service-acl`/
//! `grant-profile-acl`/`service-install`/`service-uninstall`/
//! `autostart-enable`/`autostart-disable`/`reset-password`/
//! `revert-to-local-admin`/`prepare-sink-config`（#630 PR-2、引数なし）/
//! `prepare-hub-tls`（#644 PR1a、無しか`--renew`だけ）/
//! prepare-lan-tls（DNS/IP と任意の --replace）/lan-tls-fingerprint（引数なし）/
//! `prepare-identity`（無しか`--replace`だけ）/`identity-fingerprint`（引数なし））- フリーフォームなコマンド文字列は
//! 一切受け付けない（昇格プロセスへ任意コマンドを渡させないための
//! セキュリティ境界）。`setup-operators`は追加ユーザー名を1個まで、
//! `grant-service-acl`は`[service-name]`を1個まで（省略時は`BantoHub`固定 -
//! S6 申し送りの follow-up、`service_elevated`モジュール doc「S6 申し送りの
//! follow-up」節参照。`apps/banto-hub-sink`が`grant-service-acl
//! BantoHubSink`として呼ぶ）、`grant-profile-acl`は`[username] [profile-id]`
//! を2個まで、`reset-password`は`<username> [profile-id]`を1〜2個
//! （`username`は省略不可）、`revert-to-local-admin`は`[profile-id]`を
//! 1個まで、それぞれ引数として受け付ける（省略時は現在の対話ユーザー／
//! 既定 profile - `service_elevated`のモジュール doc参照）。
//! **`reset-password`の新パスワード自体は引数に含めない** - プロセス
//! 一覧・シェル履歴に残さないため、実行後に標準入力から対話的に読む
//! （`service_elevated`モジュール doc「ロックダウン回復アクション」節参照）。
//!
//! 実装本体は[`banto_hub_core::service_elevated`]（lib crate 側に置き、
//! `banto-hub.exe`とテストコードの両方から検証しやすくしている）- この
//! ファイルは引数パース＋dispatch＋終了コードだけを持つ薄い CLI シェル。
//!
//! ## 非 Windows ビルド
//!
//! banto-hub は Windows 専用製品だが、このワークスペース自体は非 Windows
//! でも`cargo check --workspace --all-targets`が通る必要がある
//! （`bin/banto_hub/win_service.rs`と同じ事情）。非 Windows では引数を見ずに
//! 案内だけ出して`exit(0)`する（そもそも呼ばれる想定がない - 誤って
//! 実行された場合もエラー終了にはしない）。

#[cfg(windows)]
fn main() {
    use banto_hub_core::service_elevated::ElevatedAction;

    // #392 B3-3b（監査 C4）: 昇格したプロセスの作業フォルダは呼び出し元が選べるので、
    // これから読み込む DLL の探し先を System32 に限る（失敗しても続ける。既定の
    // SafeDllSearchMode でも System32 は作業フォルダより先）。
    // SAFETY: プロセス全体の設定を変えるだけで、ポインタを渡さない。
    unsafe {
        windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(
            windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
    }

    let args: Vec<String> = std::env::args().skip(1).collect();

    let Some(action_arg) = args.first() else {
        print_usage();
        std::process::exit(1);
    };

    let Some(action) = ElevatedAction::parse(action_arg) else {
        eprintln!(
            "banto-hub-elev: 不明な action '{action_arg}' です（固定の15種類のみ受け付けます）"
        );
        print_usage();
        std::process::exit(1);
    };

    let extra_args = &args[1..];
    if let Err(err) = banto_hub_core::service_elevated::run(action, extra_args) {
        // 頭（`banto-hub-elev: `）は`failure_line`が 1 回だけ付ける（#642、#641 の実機確認の
        // Nit 6: 文言に頭があるのにここでも付けて二重になっていた）。
        eprintln!("{}", banto_hub_core::service_elevated::failure_line(&err));
        std::process::exit(1);
    }

    println!("banto-hub-elev: '{action}' が完了しました");
}

#[cfg(windows)]
fn print_usage() {
    use banto_hub_core::service_elevated::ElevatedAction;

    eprintln!("banto-hub-elev: 使用法: banto-hub-elev.exe <action> [args...]");
    eprintln!(
        "banto-hub-elev:   action = {}",
        ElevatedAction::ALL_NAMES.join(" | ")
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe setup-operators [ユーザー名（省略時は現在の対話ユーザー）]"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe grant-service-acl [サービス名（省略時は BantoHub。BantoHubSink 等も指定可）]"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe grant-profile-acl [ユーザー名] [profile-id]（両方省略時は現在の対話ユーザー・既定 profile）"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe reset-password <ユーザー名> [profile-id]（新パスワードは実行後に標準入力から入力、profile-id省略時は既定 profile）"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe revert-to-local-admin [profile-id]（ロックダウン済み→ローカル管理モードへ復帰、profile-id省略時は既定 profile）"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe prepare-sink-config（banto-hub-sink の設定ファイルの置き場 %ProgramData%\\BantoHub\\sink\\ を整える。設定ファイルを編集した後にも実行）"
    );
    eprintln!(
        "banto-hub-elev:   例: banto-hub-elev.exe prepare-hub-tls [--renew]（Hub の loopback TLS の鍵と証明書を %ProgramData%\\BantoHub\\tls\\ に作る。既にあれば確かめて保つ。--renew で作り直す - 作り直したら、証明書を pin しているクライアントを書き換える）"
    );
    eprintln!("banto-hub-elev:   例: banto-hub-elev.exe prepare-lan-tls [--dns <名前>]... [--ip <IPv4>]... [--replace]（LAN の名前か IPv4 が必要）");
    eprintln!("banto-hub-elev:   例: banto-hub-elev.exe lan-tls-fingerprint（LAN 専用の証明書の指紋を表示）");
    eprintln!("banto-hub-elev:   例: banto-hub-elev.exe prepare-identity [--replace]（共通認証の発行元の鍵を準備。--replace は鍵を作り直し、既存の参加アプリの資格を失効させます）");
    eprintln!("banto-hub-elev:   例: banto-hub-elev.exe identity-fingerprint（共通認証の発行元の公開鍵の指紋を表示）");
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "banto-hub-elev: このツールは Windows 専用です（UAC 昇格・ローカルグループ・SCM 操作は Windows API のみに依存します）"
    );
    std::process::exit(0);
}
