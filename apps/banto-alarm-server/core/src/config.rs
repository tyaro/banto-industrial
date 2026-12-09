//! 設定ファイル `banto-alarm-server.toml` とコマンドラインの指定。
//!
//! ## 書式（すべての項目・既定値つき）
//!
//! ```toml
//! # 平文の待ち受けのアドレス。既定 127.0.0.1:8725（ChronoGazer 8721・Hub 8722・Hub の TLS 8723 と
//! # 衝突しない）。ループバックだけを受け、それ以外は起動のときに断る（パスワードとトークンを
//! # 平文で LAN に流さない）。LAN へ出すのは下の `tls_listen`。
//! listen = "127.0.0.1:8725"
//! # TLS の待ち受けのアドレス（P7b-3。任意。無ければ TLS では待ち受けない）。IPv4 だけ
//! # （例 "0.0.0.0:8726"・"192.168.11.5:8726"・同じ PC だけなら "127.0.0.1:8726"）。既定の
//! # ポートは 8726（[`DEFAULT_TLS_PORT`]）。身元は下の `[tls]` か置き場の `tls\`
//! # （[`crate::place::tls::listen_identity`]）。期限切れ・まだ有効でない証明書では起動しない。
//! tls_listen = "0.0.0.0:8726"
//! # データのフォルダ（SQLite と二重起動の診断ファイルを置く）。コマンドラインの
//! # `--data-dir` が優先。どちらにも無ければ起動しない。
//! data_dir = 'D:\BantoAlarmServer\data'
//! # 判定するタグの Hub の id（設計 §5・§6）。未設定なら status の `hub_id` は null。
//! hub_id = "…"
//!
//! # 判定するタグを購読する Hub（P3b。無ければ購読しない＝Engine はずっと未接続）。
//! # `hub_id` も要る。
//! [hub]
//! # Hub の URL（`banto-tagclient` の Endpoint。http:// か https://）。
//! url = "https://127.0.0.1:8723"
//! # Hub で発行した API キー（`read` のスコープ）。このファイルに平文で置く（下の「秘密」）。
//! api_key = "bh_xxxxxxxx.yyyyyyyy"
//! # https のとき、確かめた Hub の証明書の PEM を 1〜2 件（任意。無ければ OS の信頼の
//! # 根で確かめる）。Hub のサイドカーの `hub_tls_pinned_certs` と同じ形。
//! tls_pinned_certs = []
//!
//! # 待ち受けの TLS に管理者の用意した PEM を使うとき（P7b-2。任意。無ければ置き場の
//! # `tls\` に `prepare-tls` が作った自己署名を使う）。どちらも絶対パスで、両方を書く。
//! # 置き場の外なら、そのファイルとフォルダにも置き場と同じ保護の確かめをかける
//! # （[`crate::place::tls`]）。
//! [tls]
//! cert = 'D:\certs\alarm.crt'
//! key = 'D:\certs\alarm.key'
//! ```
//!
//! 未知のキーは断る（`deny_unknown_fields`。綴りの間違いを黙って既定値にしない。
//! banto-hub-sink の設定と同じ流儀）。
//!
//! ## ファイルの探し方
//!
//! - `--config <path>` があればそのファイル（無ければ起動しない）。
//! - 無ければ `--data-dir` のフォルダの `banto-alarm-server.toml`（あれば読む。無ければ
//!   既定値）。
//!
//! 置き場の保護（SYSTEM・Administrators だけが開ける置き場。Hub の sink の #630）は
//! [`crate::place`]（P7a）。実行ファイルは既定でそちらを通して読み、[`Config::load`]（保護を
//! 確かめずに普通に読む）を使うのはコンソールで `--allow-unprotected-place` を付けたとき
//! （開発・試験）だけ。
//!
//! ## 秘密（`[hub].api_key`）
//!
//! Hub のサイドカー（`banto-hub-sink` の `api_key`）と同じく設定ファイルに平文で置き、
//! [`HubConfig`] の `Debug` は手書きで中身を出さない（ログに漏らさない）。値は
//! `banto_tagclient::SecretApiKey` に渡すためだけに読む。置き場の ACL での保護は
//! [`crate::place`]（P7a）。ループバックの平文 HTTP を断るか（サイドカーは断る。#644）は
//! P7b（TLS）で揃える。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// 待ち受けの既定のポート（ChronoGazer 8721・Hub 8722・Hub の TLS 8723 と衝突しない）。
pub const DEFAULT_PORT: u16 = 8725;
/// 待ち受けの既定のアドレス。
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8725";
/// TLS の待ち受け（`tls_listen`）の既定のポート（案内に出す。ChronoGazer 8721・Hub 8722・
/// Hub の TLS 8723・警報の平文 8725 と衝突しない）。`tls_listen` を書かなければ TLS では
/// 待ち受けない（既定で LAN に開かない）。
pub const DEFAULT_TLS_PORT: u16 = 8726;
/// データのフォルダに置く設定ファイルの名前（`--config` が無いときに探す）。
pub const CONFIG_FILE_NAME: &str = "banto-alarm-server.toml";

/// 起動に使う設定（ファイルとコマンドラインを合わせ、確かめた後のもの）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// 平文の待ち受けのアドレス（ループバックだけ。[`Config::validate`]）。
    pub listen: SocketAddr,
    /// TLS の待ち受けのアドレス（P7b-3。IPv4 だけ。無ければ TLS では待ち受けない）。
    pub tls_listen: Option<SocketAddr>,
    /// データのフォルダ。
    pub data_dir: PathBuf,
    /// 判定するタグの Hub の id。
    pub hub_id: Option<String>,
    /// 購読する Hub（P3b）。
    pub hub: Option<HubConfig>,
    /// 待ち受けの TLS に使う管理者の PEM（P7b-2。無ければ置き場の `tls\`）。
    pub tls: Option<TlsFilesConfig>,
}

/// 管理者の用意した TLS の証明書と鍵（設定の `[tls]`）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsFilesConfig {
    /// 証明書の PEM（絶対パス）。
    pub cert: PathBuf,
    /// 秘密鍵の PEM（絶対パス。パスだけで、中身は設定に入らない）。
    pub key: PathBuf,
}

/// 購読する Hub の接続先（モジュール doc「秘密」）。
#[derive(Clone, PartialEq, Eq)]
pub struct HubConfig {
    /// Hub の URL。
    pub url: String,
    /// API キー（`Debug` に出さない）。
    pub api_key: String,
    /// https のときの証明書の pin（PEM）。
    pub tls_pinned_certs: Vec<String>,
}

impl std::fmt::Debug for HubConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubConfig")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .field("tls_pinned_certs", &self.tls_pinned_certs.len())
            .finish()
    }
}

/// 設定ファイルの中身（そのまま）。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    listen: Option<String>,
    tls_listen: Option<String>,
    data_dir: Option<PathBuf>,
    hub_id: Option<String>,
    hub: Option<FileHubConfig>,
    tls: Option<TlsFilesConfig>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileHubConfig {
    url: String,
    api_key: String,
    #[serde(default)]
    tls_pinned_certs: Vec<String>,
}

impl std::fmt::Debug for FileHubConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileHubConfig")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// コマンドラインで受けた指定。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CliArgs {
    /// `--config <path>`。
    pub config: Option<PathBuf>,
    /// `--data-dir <path>`。
    pub data_dir: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("設定ファイル {path} を読めません: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("設定ファイル {path} の書式が正しくありません: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("待ち受けのアドレス '{0}' を読めません（例: 127.0.0.1:8725。ホスト名ではなく IP で書きます）")]
    InvalidListen(String),
    #[error(
        "平文の待ち受けのアドレス {0} はループバックではありません。平文の listen は \
         127.0.0.1 などのループバックだけです（パスワードとトークンを平文で LAN に流さないため）。\
         LAN で待ち受けるときは listen をループバックに戻し、TLS の tls_listen \
         （例 \"0.0.0.0:{DEFAULT_TLS_PORT}\"）と証明書（prepare-tls）を用意します"
    )]
    NonLoopbackListen(SocketAddr),
    #[error(
        "TLS の待ち受けのアドレス '{0}' を読めません（例: 0.0.0.0:{DEFAULT_TLS_PORT}。IPv4 の IP と\
         ポートで書きます）"
    )]
    InvalidTlsListen(String),
    #[error(
        "TLS の待ち受けのアドレス {0} は IPv6 です。IPv6 では待ち受けません（IPv4 で書きます）"
    )]
    Ipv6TlsListen(SocketAddr),
    #[error(
        "tls_listen のポート {0} が listen と同じです（別のポートにします。既定は {DEFAULT_TLS_PORT}）"
    )]
    SamePortAsListen(u16),
    #[error("データのフォルダが指定されていません（--data-dir か設定ファイルの data_dir）")]
    MissingDataDir,
    #[error("hub_id が空です（使わないなら行ごと消します）")]
    EmptyHubId,
    #[error(
        "[hub] がありますが hub_id が設定されていません（購読する Hub を hub_id で確かめます）"
    )]
    HubWithoutHubId,
    #[error("[tls].{field} が正しくありません: {message}")]
    InvalidTls {
        field: &'static str,
        message: &'static str,
    },
    #[error("[hub].{field} が正しくありません: {message}")]
    InvalidHub {
        field: &'static str,
        message: &'static str,
    },
}

impl Config {
    /// 既定の待ち受けで、`data_dir` だけを決めた設定（試験・最小の起動）。
    pub fn with_data_dir(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            listen: DEFAULT_LISTEN
                .parse()
                .expect("DEFAULT_LISTEN は正しいアドレス"),
            tls_listen: None,
            data_dir: data_dir.into(),
            hub_id: None,
            hub: None,
            tls: None,
        }
    }

    /// 起動の前の確かめ（[`crate::server::start`] も最初に呼ぶ）。
    pub fn validate(&self) -> Result<(), ConfigError> {
        if !self.listen.ip().is_loopback() {
            return Err(ConfigError::NonLoopbackListen(self.listen));
        }
        if let Some(tls_listen) = self.tls_listen {
            if !tls_listen.is_ipv4() {
                return Err(ConfigError::Ipv6TlsListen(tls_listen));
            }
            // ポート 0（OS が選ぶ。試験）は重ならない。同じポートは、アドレスが違っても
            // 0.0.0.0 と 127.0.0.1 が重なるので断る。
            if tls_listen.port() != 0 && tls_listen.port() == self.listen.port() {
                return Err(ConfigError::SamePortAsListen(tls_listen.port()));
            }
        }
        if self
            .hub_id
            .as_deref()
            .is_some_and(|id| id.trim().is_empty())
        {
            return Err(ConfigError::EmptyHubId);
        }
        if let Some(hub) = &self.hub {
            if self.hub_id.is_none() {
                return Err(ConfigError::HubWithoutHubId);
            }
            hub.validate()?;
        }
        if let Some(tls) = &self.tls {
            tls.validate()?;
        }
        Ok(())
    }

    /// コマンドラインの指定から設定を組み立てて確かめる（モジュール doc「ファイルの探し方」）。
    pub fn load(cli: &CliArgs) -> Result<Self, ConfigError> {
        let file = match (&cli.config, &cli.data_dir) {
            (Some(path), _) => Some((read_file(path)?, path.clone())),
            (None, Some(dir)) => {
                let path = dir.join(CONFIG_FILE_NAME);
                match std::fs::read_to_string(&path) {
                    Ok(raw) => Some((raw, path)),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                    Err(source) => return Err(ConfigError::Read { path, source }),
                }
            }
            (None, None) => None,
        };
        Self::from_file_text(
            cli,
            file.as_ref()
                .map(|(raw, path)| (raw.as_str(), path.as_path())),
            None,
        )
    }

    /// 読んだ設定ファイルの中身（無ければ `None`）とコマンドラインの指定から組み立てて確かめる。
    /// `default_data_dir` は `--data-dir` も設定の `data_dir` も無いときのデータのフォルダ
    /// （保護された既定の置き場。[`crate::place`]）。ファイルの読み方は呼ぶ側が決める
    /// （[`Config::load`] は普通に読み、[`crate::place`] は保護を確かめたハンドルで読む）。
    pub fn from_file_text(
        cli: &CliArgs,
        file: Option<(&str, &Path)>,
        default_data_dir: Option<&Path>,
    ) -> Result<Self, ConfigError> {
        let parsed = match file {
            Some((raw, path)) => parse(raw, path)?,
            None => FileConfig::default(),
        };
        let listen = parsed.listen.as_deref().unwrap_or(DEFAULT_LISTEN);
        let listen: SocketAddr = listen
            .parse()
            .map_err(|_| ConfigError::InvalidListen(listen.to_owned()))?;
        let tls_listen = parsed
            .tls_listen
            .as_deref()
            .map(|text| {
                text.parse::<SocketAddr>()
                    .map_err(|_| ConfigError::InvalidTlsListen(text.to_owned()))
            })
            .transpose()?;
        let data_dir = cli
            .data_dir
            .clone()
            .or(parsed.data_dir)
            .or_else(|| default_data_dir.map(Path::to_path_buf))
            .ok_or(ConfigError::MissingDataDir)?;
        let config = Self {
            listen,
            tls_listen,
            data_dir,
            hub_id: parsed.hub_id,
            hub: parsed.hub.map(|hub| HubConfig {
                url: hub.url.trim().to_owned(),
                api_key: hub.api_key.trim().to_owned(),
                tls_pinned_certs: hub.tls_pinned_certs,
            }),
            tls: parsed.tls,
        };
        config.validate()?;
        Ok(config)
    }
}

impl HubConfig {
    /// URL・API キー・pin を確かめる（`banto-tagclient` が受ける形か）。
    pub fn validate(&self) -> Result<(), ConfigError> {
        let endpoint =
            banto_tagclient::Endpoint::new(&self.url).map_err(|_| ConfigError::InvalidHub {
                field: "url",
                message: "http:// または https:// の URL を指定してください",
            })?;
        if self.api_key.is_empty() || !self.api_key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err(ConfigError::InvalidHub {
                field: "api_key",
                message: "空でない ASCII の文字列（空白なし）を指定してください",
            });
        }
        let loopback = endpoint.host().is_some_and(is_loopback_host);
        if loopback && endpoint.scheme() == "http" {
            return Err(ConfigError::InvalidHub {
                field: "url",
                message: "ループバックの平文 http は使えません。Hub の TLS の口（https）と tls_pinned_certs を設定してください",
            });
        }
        if loopback && self.tls_pinned_certs.is_empty() {
            return Err(ConfigError::InvalidHub {
                field: "tls_pinned_certs",
                message:
                    "ループバックの https には Hub の証明書の PEM（tls_pinned_certs）が要ります",
            });
        }
        if !self.tls_pinned_certs.is_empty() {
            if endpoint.scheme() != "https" {
                return Err(ConfigError::InvalidHub {
                    field: "tls_pinned_certs",
                    message: "証明書の pin は https の URL のときだけ使えます",
                });
            }
            banto_tagclient::PinnedHubTls::from_pem(&self.tls_pinned_certs).map_err(|_| {
                ConfigError::InvalidHub {
                    field: "tls_pinned_certs",
                    message: "Hub の証明書の PEM を 1〜2 件指定してください",
                }
            })?;
        }
        Ok(())
    }
}

impl TlsFilesConfig {
    /// パスの形を確かめる（絶対パス・`.`/`..` なし・同じファイルでない）。中身と保護は
    /// 読むとき（[`crate::place::tls`]）。
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (field, path) in [("cert", &self.cert), ("key", &self.key)] {
            if !path.is_absolute() {
                return Err(ConfigError::InvalidTls {
                    field,
                    message: "絶対パスで指定します",
                });
            }
            if path.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::CurDir | std::path::Component::ParentDir
                )
            }) || path.file_name().is_none()
            {
                return Err(ConfigError::InvalidTls {
                    field,
                    message: "「.」や「..」を含まないファイルのパスを指定します",
                });
            }
        }
        if banto_safe_root::guard::paths_match(&self.cert, &self.key) {
            return Err(ConfigError::InvalidTls {
                field: "key",
                message: "証明書と秘密鍵は別のファイルにします",
            });
        }
        Ok(())
    }
}

/// ループバックのホストか（`banto-hub-sink` の同名の関数と同じ規則）。
fn is_loopback_host(host: &str) -> bool {
    host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|addr| addr.to_canonical().is_loopback())
}

fn read_file(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })
}

fn parse(raw: &str, path: &Path) -> Result<FileConfig, ConfigError> {
    toml::from_str(raw).map_err(|err| ConfigError::Parse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join(CONFIG_FILE_NAME);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn without_a_file_the_listen_is_the_loopback_default() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(&CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        })
        .unwrap();
        assert_eq!(config.listen, DEFAULT_LISTEN.parse().unwrap());
        assert_eq!(config.listen.port(), DEFAULT_PORT);
        assert_eq!(config.hub_id, None);
    }

    #[test]
    fn the_file_in_the_data_dir_is_read_and_the_cli_data_dir_wins() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "listen = \"127.0.0.1:9000\"\nhub_id = \"hub-a\"\ndata_dir = 'elsewhere'\n",
        );
        let config = Config::load(&CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        })
        .unwrap();
        assert_eq!(config.listen.port(), 9000);
        assert_eq!(config.hub_id.as_deref(), Some("hub-a"));
        assert_eq!(config.data_dir, dir.path());
    }

    #[test]
    fn the_data_dir_can_come_from_the_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "data_dir = 'from-file'\n");
        let config = Config::load(&CliArgs {
            config: Some(path),
            data_dir: None,
        })
        .unwrap();
        assert_eq!(config.data_dir, PathBuf::from("from-file"));
    }

    #[test]
    fn a_non_loopback_listen_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for listen in ["0.0.0.0:8725", "192.168.11.5:8725", "[::]:8725"] {
            write(dir.path(), &format!("listen = \"{listen}\"\n"));
            let err = Config::load(&CliArgs {
                config: None,
                data_dir: Some(dir.path().to_path_buf()),
            })
            .unwrap_err();
            assert!(
                matches!(err, ConfigError::NonLoopbackListen(_)),
                "{listen}: {err}"
            );
            // 案内に TLS の tls_listen を出す。
            assert!(err.to_string().contains("tls_listen"), "{err}");
            assert!(err.to_string().contains("0.0.0.0:8726"), "{err}");
        }
    }

    #[test]
    fn the_tls_listen_is_ipv4_on_another_port_and_absent_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        };
        // 既定は TLS で待ち受けない（LAN に開かない）。
        assert_eq!(Config::load(&cli).unwrap().tls_listen, None);
        for tls_listen in ["0.0.0.0:8726", "192.168.11.5:8726", "127.0.0.1:8726"] {
            write(dir.path(), &format!("tls_listen = \"{tls_listen}\"\n"));
            let config = Config::load(&cli).unwrap();
            assert_eq!(config.tls_listen, Some(tls_listen.parse().unwrap()));
            assert_eq!(config.listen, DEFAULT_LISTEN.parse().unwrap());
        }
        write(dir.path(), "tls_listen = \"[::]:8726\"\n");
        let err = Config::load(&cli).unwrap_err();
        assert!(matches!(err, ConfigError::Ipv6TlsListen(_)), "{err}");
        write(dir.path(), "tls_listen = \"alarm-pc:8726\"\n");
        let err = Config::load(&cli).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidTlsListen(_)), "{err}");
        write(dir.path(), "tls_listen = \"0.0.0.0:8725\"\n");
        let err = Config::load(&cli).unwrap_err();
        assert!(matches!(err, ConfigError::SamePortAsListen(8725)), "{err}");
    }

    #[test]
    fn unknown_keys_missing_data_dir_and_bad_listen_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "lisen = \"127.0.0.1:1\"\n");
        let err = Config::load(&CliArgs {
            config: Some(path),
            data_dir: None,
        })
        .unwrap_err();
        assert!(matches!(err, ConfigError::Parse { .. }), "{err}");

        let err = Config::load(&CliArgs::default()).unwrap_err();
        assert!(matches!(err, ConfigError::MissingDataDir), "{err}");

        write(dir.path(), "listen = \"localhost:8725\"\n");
        let err = Config::load(&CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        })
        .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidListen(_)), "{err}");
    }

    #[test]
    fn the_hub_section_is_read_checked_and_the_key_is_not_in_debug() {
        let dir = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        };
        write(
            dir.path(),
            "hub_id = \"hub-a\"
[hub]
url = \"http://192.168.0.5:8722\"
api_key = \"bh_secret.value\"
",
        );
        let config = Config::load(&cli).unwrap();
        let hub = config.hub.as_ref().unwrap();
        assert_eq!(hub.url, "http://192.168.0.5:8722");
        assert!(!format!("{config:?}").contains("bh_secret"));

        write(
            dir.path(),
            "[hub]
url = \"http://192.168.0.5:8722\"
api_key = \"k\"
",
        );
        let err = Config::load(&cli).unwrap_err();
        assert!(matches!(err, ConfigError::HubWithoutHubId), "{err}");

        for body in [
            "hub_id = \"h\"
[hub]
url = \"ftp://x\"
api_key = \"k\"
",
            "hub_id = \"h\"
[hub]
url = \"http://192.168.0.5:1\"
api_key = \"a b\"
",
            "hub_id = \"h\"
[hub]
url = \"http://192.168.0.5:1\"
api_key = \"k\"
tls_pinned_certs = [\"x\"]
",
        ] {
            write(dir.path(), body);
            let err = Config::load(&cli).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidHub { .. }),
                "{body}: {err}"
            );
        }
    }

    fn hub_error(url: &str, pins: &[String]) -> Option<ConfigError> {
        HubConfig {
            url: url.to_owned(),
            api_key: "k".to_owned(),
            tls_pinned_certs: pins.to_vec(),
        }
        .validate()
        .err()
    }

    /// 試験用の自己署名の PEM（Hub のサイドカーの試験と同じく OpenSSL で作る）。
    fn temporary_cert_pem() -> String {
        let dir = tempfile::tempdir().unwrap();
        let (cert, key) = (dir.path().join("c.pem"), dir.path().join("c.key"));
        let output = std::process::Command::new("openssl")
            .args([
                "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            ])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .args([
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=DNS:localhost,IP:127.0.0.1",
            ])
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .output()
            .expect("OpenSSL is required for temporary test certificates");
        assert!(output.status.success());
        std::fs::read_to_string(&cert).unwrap()
    }

    /// 雛形の `from` がちょうど 1 回だけ現れることを確かめて `to` に置き換える。
    fn replace_once(body: &str, from: &str, to: &str) -> String {
        assert_eq!(body.matches(from).count(), 1, "雛形が変わった: {from}");
        body.replacen(from, to, 1)
    }

    #[test]
    fn the_bundled_example_is_refused_as_is_and_loads_once_filled_in() {
        const EXAMPLE: &str = include_str!("../../host/assets/banto-alarm-server.toml.example");
        let dir = tempfile::tempdir().unwrap();
        let cli = CliArgs {
            config: None,
            data_dir: Some(dir.path().to_path_buf()),
        };

        // 1. そのままは空の hub_id で断られる。
        write(dir.path(), EXAMPLE);
        let err = Config::load(&cli).unwrap_err();
        assert!(matches!(err, ConfigError::EmptyHubId), "{err}");

        // 2. 必須の 3 つを埋めると読める。
        let pem = temporary_cert_pem();
        let filled = replace_once(EXAMPLE, "hub_id = \"\"", "hub_id = \"hub-a\"");
        let filled = replace_once(&filled, "api_key = \"\"", "api_key = \"bh_test.key\"");
        let filled = replace_once(
            &filled,
            "tls_pinned_certs = []",
            &format!(
                "tls_pinned_certs = [\"\"\"
{pem}\"\"\"]"
            ),
        );
        write(dir.path(), &filled);
        let config = Config::load(&cli).unwrap();
        assert_eq!(config.hub_id.as_deref(), Some("hub-a"));
        assert_eq!(config.hub.as_ref().unwrap().url, "https://127.0.0.1:8723");
        assert_eq!(config.tls_listen, None);
        assert_eq!(config.listen, DEFAULT_LISTEN.parse().unwrap());

        // 3. コメントの tls_listen の例もそのまま通る。
        let with_tls = replace_once(
            &filled,
            "# tls_listen = \"0.0.0.0:8726\"",
            "tls_listen = \"0.0.0.0:8726\"",
        );
        write(dir.path(), &with_tls);
        let config = Config::load(&cli).unwrap();
        assert_eq!(config.tls_listen, Some("0.0.0.0:8726".parse().unwrap()));
    }

    #[test]
    fn loopback_plain_http_to_the_hub_is_refused_but_another_host_is_allowed() {
        for url in [
            "http://127.0.0.1:8722",
            "http://localhost:8722",
            "http://LOCALHOST.:8722",
            "http://[::1]:8722",
            "http://[::ffff:127.0.0.1]:8722",
        ] {
            let err = hub_error(url, &[]).unwrap_or_else(|| panic!("{url} が通った"));
            assert!(
                matches!(err, ConfigError::InvalidHub { field: "url", .. }),
                "{url}: {err}"
            );
        }
        assert!(hub_error("http://192.168.0.5:8722", &[]).is_none());
        assert!(hub_error("http://hub.example:8722", &[]).is_none());
    }

    #[test]
    fn loopback_https_needs_a_pin_and_passes_with_one() {
        let err = hub_error("https://127.0.0.1:8723", &[]).unwrap();
        assert!(
            matches!(
                err,
                ConfigError::InvalidHub {
                    field: "tls_pinned_certs",
                    ..
                }
            ),
            "{err}"
        );
        assert!(hub_error("https://localhost:8723", &[]).is_some());
        let pem = temporary_cert_pem();
        assert!(hub_error("https://127.0.0.1:8723", &[pem]).is_none());
        // 別ホストの https は pin 無しでも OS の信頼の根で確かめる。
        assert!(hub_error("https://hub.example:8723", &[]).is_none());
    }

    #[test]
    fn the_tls_section_takes_two_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let load = |body: &str| {
            write(root, body);
            Config::load(&CliArgs {
                config: None,
                data_dir: Some(root.to_path_buf()),
            })
        };
        let cert = root.join("a.crt");
        let key = root.join("a.key");
        let config = load(&format!(
            "[tls]\ncert = '{}'\nkey = '{}'\n",
            cert.display(),
            key.display()
        ))
        .unwrap();
        assert_eq!(config.tls, Some(TlsFilesConfig { cert, key }));
        assert_eq!(load("").unwrap().tls, None);
        for (body, field) in [
            ("[tls]\ncert = 'a.crt'\nkey = 'a.key'\n".to_string(), "cert"),
            (
                format!(
                    "[tls]\ncert = '{}'\nkey = '{}'\n",
                    root.join("a.crt").display(),
                    root.join("x").join("..").join("a.key").display()
                ),
                "key",
            ),
            (
                format!(
                    "[tls]\ncert = '{0}'\nkey = '{0}'\n",
                    root.join("a.pem").display()
                ),
                "key",
            ),
        ] {
            match load(&body) {
                Err(ConfigError::InvalidTls { field: got, .. }) => assert_eq!(got, field, "{body}"),
                other => panic!("{body}: {other:?}"),
            }
        }
        // 片方だけ・未知のキーは断る。
        assert!(matches!(
            load(&format!(
                "[tls]\ncert = '{}'\n",
                root.join("a.crt").display()
            )),
            Err(ConfigError::Parse { .. })
        ));
        assert!(matches!(
            load(&format!(
                "[tls]\ncert = '{0}'\nkey = '{0}.key'\npassword = 'x'\n",
                root.join("a.crt").display()
            )),
            Err(ConfigError::Parse { .. })
        ));
    }
}
