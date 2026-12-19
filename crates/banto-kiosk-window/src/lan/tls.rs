//! TLS の標準検証を保ったまま、HTTP 送信前に同じ接続の末端証明書を照合する。
use super::LanError;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error, SignatureScheme};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub(super) fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(banto_tls_provider::ring_provider())
}

/// 証明書の失敗を通常の通信断と区別するため、要求ごとに検証結果を持つ。
/// reqwest のエラーメッセージや OS の言語には依存しない。
#[derive(Debug)]
pub(super) struct Verification {
    normal: Arc<dyn ServerCertVerifier>,
    pin: [u8; 32],
    failed: AtomicBool,
}

pub(super) fn session(
    pin: [u8; 32],
    normal: Arc<dyn ServerCertVerifier>,
) -> Result<(ClientConfig, Arc<Verification>), LanError> {
    let verification = Arc::new(Verification {
        normal,
        pin,
        failed: AtomicBool::new(false),
    });
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|_| LanError::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(verification.clone())
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::disabled();
    config.enable_early_data = false;
    Ok((config, verification))
}

impl Verification {
    fn mark_failed(&self, _: &Error) {
        self.failed.store(true, Ordering::Release);
    }

    pub(super) fn classify(&self, error: &reqwest::Error) -> LanError {
        if self.failed.load(Ordering::Acquire) {
            return LanError::Tls;
        }
        // 検証器が呼ばれる前のプロトコルエラーも TLS エラーとして扱う。
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(err) = cause {
            if err.is::<Error>()
                || err
                    .downcast_ref::<std::io::Error>()
                    .and_then(|io| io.get_ref())
                    .is_some_and(|source| source.is::<Error>())
            {
                return LanError::Tls;
            }
            cause = err.source();
        }
        LanError::Transport
    }
}

impl ServerCertVerifier for Verification {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let pin: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if pin != self.pin {
            self.failed.store(true, Ordering::Release);
            return Err(Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ));
        }
        self.normal
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            .inspect_err(|e| self.mark_failed(e))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.normal
            .verify_tls12_signature(message, cert, dss)
            .inspect_err(|e| self.mark_failed(e))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.normal
            .verify_tls13_signature(message, cert, dss)
            .inspect_err(|e| self.mark_failed(e))
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.normal.supported_verify_schemes()
    }
}
