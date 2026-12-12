//! LAN TLS は明示指定のときだけ開く。loopback の発行元・シェルとは別の身元で、
//! 起動前に検査と bind まで済ませ、DB のロックダウンが確認できるまで受け付けない。

use super::{identity, log_err_line, log_line, HubHostKind, ProfileDirs, WriteLedger};
use crate::lan_tls::{self, CheckedIdentity, Validity, MAX_PEM_BYTES};
use crate::tls_listener::{BoundTls, RunningTlsListener};
use std::ffi::OsString;
use std::io::Read;
use std::net::{IpAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const LISTEN: &str = "BANTO_HUB_LAN_TLS_LISTEN";
const CERT: &str = "BANTO_HUB_LAN_TLS_CERT";
const KEY: &str = "BANTO_HUB_LAN_TLS_KEY";

pub(super) struct Config {
    listen: SocketAddrV4,
    files: Option<(PathBuf, PathBuf)>,
}

impl Config {
    pub(super) fn from_env(host: HubHostKind) -> Result<Option<Self>, String> {
        Self::parse(
            host,
            std::env::var_os(LISTEN),
            std::env::var_os(CERT),
            std::env::var_os(KEY),
        )
    }

    fn parse(
        host: HubHostKind,
        listen: Option<OsString>,
        cert: Option<OsString>,
        key: Option<OsString>,
    ) -> Result<Option<Self>, String> {
        if listen.is_none() && cert.is_none() && key.is_none() {
            return Ok(None);
        }
        let listen = listen
            .as_deref()
            .and_then(|value| value.to_str())
            .and_then(|value| value.parse::<SocketAddrV4>().ok())
            .filter(|addr| addr.port() != 0 && addr.port() != banto_hub_tls_trust::DEFAULT_TLS_PORT)
            .ok_or_else(|| {
                format!("{LISTEN} に IPv4:ポート を指定してください（0・8723 は使用できません）")
            })?;
        let files = match (host, cert, key) {
            (HubHostKind::Console, Some(cert), Some(key))
                if !cert.is_empty() && !key.is_empty() =>
            {
                Some((cert.into(), key.into()))
            }
            (HubHostKind::Console, _, _) => {
                return Err(format!(
                    "コンソールの LAN TLS には {CERT} と {KEY} の両方が必要です"
                ))
            }
            (HubHostKind::Service, None, None) => None,
            (HubHostKind::Service, _, _) => {
                return Err(format!(
                    "サービスの LAN TLS は固定保管庫を使います。{CERT} と {KEY} は指定できません"
                ))
            }
            (HubHostKind::Shell, _, _) => {
                return Err("デスクトップシェルでは LAN TLS を使用できません".into())
            }
        };
        Ok(Some(Self { listen, files }))
    }

    pub(super) async fn bind(
        self,
        host: HubHostKind,
        profile: &str,
        db_pinned: bool,
        dirs: Option<&ProfileDirs>,
    ) -> Result<Pending, String> {
        let checked = match self.files {
            Some((cert, key)) => {
                let cert = read_pem(&cert, CERT)?;
                let key = read_pem(&key, KEY)?;
                lan_tls::validate_identity(&cert, &key, now())?
            }
            None => {
                if !identity::protected_service_profile(host, profile, db_pinned, dirs)
                    .map_err(|err| err.to_string())?
                {
                    return Err("LAN TLS の固定保管庫は Windows の保護された既定サービスの DB でだけ使用できます".into());
                }
                lan_tls::load()?
            }
        };
        let bound = BoundTls::lan(self.listen, &checked).await?;
        let status = LanTlsStatus::new(&bound, &checked);
        Ok(Pending {
            bound,
            status,
            checked,
        })
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn read_pem(path: &Path, name: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    let invalid =
        || format!("{name} は読み取れる {MAX_PEM_BYTES} バイト以内の通常ファイルにしてください");
    let meta = path.symlink_metadata().map_err(|_| invalid())?;
    if !meta.is_file() || meta.len() > MAX_PEM_BYTES as u64 {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(invalid());
        }
    }
    let file = std::fs::File::open(path).map_err(|_| invalid())?;
    if !file.metadata().map_err(|_| invalid())?.is_file() {
        return Err(invalid());
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_PEM_BYTES + 1));
    file.take((MAX_PEM_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > MAX_PEM_BYTES {
        return Err(invalid());
    }
    Ok(bytes)
}

#[derive(Clone, Debug, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LanTlsStatus {
    listen: String,
    fingerprint: String,
    not_after_ms: i64,
    expires_soon: bool,
}

impl LanTlsStatus {
    fn new(bound: &BoundTls, checked: &CheckedIdentity) -> Self {
        Self {
            listen: bound.local_addr().to_string(),
            fingerprint: checked.fingerprint.colon_hex(),
            not_after_ms: checked.not_after_unix.saturating_mul(1000),
            expires_soon: matches!(checked.validity, Validity::ExpiresSoon { .. }),
        }
    }
    /// 再起動しない間に近づいた期限も表示する。
    pub(crate) fn refreshed(mut self) -> Self {
        self.expires_soon =
            self.not_after_ms / 1000 <= now().saturating_add(lan_tls::EXPIRY_WARNING_DAYS * 86_400);
        self
    }
}

pub(super) struct Pending {
    bound: BoundTls,
    pub(super) status: LanTlsStatus,
    checked: CheckedIdentity,
}

impl Pending {
    pub(super) fn authorize(&mut self, locked_down: bool, plain: &str) -> Result<(), String> {
        if !locked_down {
            return Err("LAN TLS はロックダウンを完了してから有効にしてください".into());
        }
        if !plain.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
            return Err(
                "LAN TLS を使うときは平文の待ち受けに loopback IP を指定してください".into(),
            );
        }
        // DB の初期化中に期限を過ぎていないか、背景処理の開始前に再検査する。
        self.checked.validity = lan_tls::validity_at(
            now(),
            self.checked.not_before_unix,
            self.checked.not_after_unix,
        );
        if matches!(
            self.checked.validity,
            Validity::NotYetValid | Validity::Expired
        ) {
            return Err(lan_tls::identity_lines(&self.checked).join("\n"));
        }
        self.status = LanTlsStatus::new(&self.bound, &self.checked);
        Ok(())
    }
    pub(super) fn serve(self, app: axum::Router, writes: &WriteLedger) -> RunningTlsListener {
        let running = self.bound.serve(app, writes);
        log_line(&format!(
            "banto-hub: LAN TLS listening at https://{}",
            running.local_addr()
        ));
        for line in lan_tls::identity_lines(&self.checked) {
            log_line(&format!("banto-hub: LAN TLS {line}"));
        }
        if self.status.expires_soon {
            log_err_line("banto-hub: [WARN] LAN TLS の証明書の期限が近づいています。証明書を更新してください");
        }
        running
    }
}

#[cfg(test)]
mod tests;
