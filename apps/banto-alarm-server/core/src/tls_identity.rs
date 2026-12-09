//! 待ち受けの TLS の身元（鍵と証明書）を作る・確かめる純関数（P7b-2、設計 §6「P7b で
//! 決めたこと」）。置き場から読む・書くのは [`crate::place::tls`]。
//!
//! ## 作る物（[`generate_identity`]、`prepare-tls`）
//!
//! - 鍵は ECDSA P-256（PKCS#8 の PEM）、証明書は自己署名の SHA-256（PEM）。rcgen と `ring`
//!   で作る（Hub の `banto-hub-elev prepare-hub-tls` と同じ版・同じ作り）。
//! - CA でない leaf（Basic Constraints の CA:FALSE を明示。rustls は CA:TRUE の end-entity を
//!   断る）、Key Usage は digitalSignature、EKU は serverAuth、CN は [`COMMON_NAME`]。
//! - SAN は呼ぶ側が渡した DNS 名・IPv4（[`SanEntry`]。既定はコンピューター名と、ループバックの
//!   `localhost`・`127.0.0.1`〔[`loopback_sans`]、P7b-3〕）。
//! - 期限は Hub の `prepare-hub-tls` と同じ暦の [`VALIDITY_YEARS`] 年（2 月 29 日は 2 月 28 日）、
//!   notBefore は時計のずれに備えて [`BACKDATE_SECS`] 前。
//!
//! ## 確かめること（[`inspect_identity`]。自分で作った物も管理者の用意した PEM も同じ）
//!
//! 1. 証明書の PEM に節がちょうど 1 つで、それが証明書（秘密鍵・2 つ目の証明書・連鎖は断る）。
//! 2. 鍵の PEM に節がちょうど 1 つで、それが秘密鍵（PKCS#8・PKCS#1・SEC1。証明書の混入は断る）。
//! 3. 鍵が rustls（`ring`）で使える種類で、鍵の公開鍵と証明書の SubjectPublicKeyInfo が一致する
//!    （rustls の `CertifiedKey::keys_match`。対になっていなければ断る）。
//! 4. Basic Constraints が CA:TRUE なら断る（無いのは leaf として通す。管理者の PEM のため）。
//!    EKU があれば serverAuth を、Key Usage があれば digitalSignature を含む。
//! 5. SAN に DNS 名か IP が 1 つ以上ある（無ければ断る。クライアントが名前を確かめられない）。
//! 6. 期限は断らずに [`Validity`] で返す（まだ有効でない・切れた・[`EXPIRY_WARNING_DAYS`] 日
//!    以内・有効）。起動を断るか警告にとどめるかは呼ぶ側（P7b-3）が決める。
//!
//! 自己署名の署名の検証はしない（管理者の PEM は CA の署名のことがあり、SCADA は指紋で固定する
//! ので、署名の正しさに頼らない）。
//!
//! ## 秘密
//!
//! 秘密鍵の PEM は [`Zeroizing`] に入れ、`Debug` に出さない（[`Identity`]・[`CheckedIdentity`]
//! の `Debug` は手書き）。理由の文言に入力の中身を含めない。
//!
//! ## Hub の `prepare-hub-tls` の部品を共有にしなかった理由
//!
//! Hub の `generate_identity`・`inspect_identity` は loopback 専用の身元の規則（SAN は
//! 127.0.0.1 だけ・鍵は P-256 だけ・CA:FALSE が必須・自己署名の検証）を固定しており、Hub の
//! クライアントの pin の根でもある。警報サーバーは LAN の名前を SAN に持ち、管理者の用意した
//! PEM（RSA・P-384・CA の署名もありうる）も受けるので規則が違う。共有にすると Hub の確かめを
//! 緩めるか引数で分けることになり、Hub の振る舞いの確かめ直しが要るため、同じ部品（rcgen・
//! x509-cert・期限の決め方・指紋の書き方）で別に書いた（P7a の「共有にしたもの・しなかった
//! もの」と同じ考え）。期限の長さ・notBefore のずらし方・指紋の書式は Hub と揃え、片方を
//! 直したらもう一方も見直す。

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use rustls::pki_types::pem::{PemObject, SectionKind};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
};
use rustls::sign::CertifiedKey;
use zeroize::Zeroizing;

/// 置き場の中の TLS のフォルダ（[`crate::place::sensitive_children`] の木）。
pub const TLS_DIR: &str = "tls";
/// 秘密鍵（PKCS#8 の PEM）。SYSTEM・Administrators だけ。
pub const KEY_FILE: &str = "alarm-server.key";
/// 証明書（PEM）。
pub const CERT_FILE: &str = "alarm-server.crt";
/// 作りかけの秘密鍵（書き終えてから [`KEY_FILE`] へ付け替える）。
pub const KEY_TEMP: &str = "alarm-server.key.new";
/// 作りかけの証明書（書き終えてから [`CERT_FILE`] へ付け替える）。
pub const CERT_TEMP: &str = "alarm-server.crt.new";
/// PEM のファイルの大きさの上限（これを超えるものは読まずに断る）。
pub const MAX_PEM_BYTES: usize = 64 * 1024;
/// 証明書の CN。
pub const COMMON_NAME: &str = "BantoAlarmServer";
/// 有効期限の長さ（暦の年。Hub の `prepare-hub-tls` と同じ 10 年）。
pub const VALIDITY_YEARS: i32 = 10;
/// notBefore を今より前にずらす長さ（Hub と同じ 1 時間）。
pub const BACKDATE_SECS: i64 = 3600;
/// 期限の近さを知らせる日数（これ以内なら [`Validity::ExpiresSoon`]）。
pub const EXPIRY_WARNING_DAYS: i64 = 30;

/// SAN の 1 つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SanEntry {
    /// DNS 名（小文字にそろえる）。
    Dns(String),
    /// IPv4 のアドレス（IPv6 は当面対象外）。
    Ip(Ipv4Addr),
}

impl std::fmt::Display for SanEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dns(name) => write!(f, "DNS:{name}"),
            Self::Ip(ip) => write!(f, "IP:{ip}"),
        }
    }
}

impl SanEntry {
    /// DNS 名を確かめて小文字にそろえる（純関数）。ラベルは英数字とハイフン（先頭・末尾の
    /// ハイフンは不可）、1〜63 文字、全体で 253 文字まで、末尾の `.` は除く。ワイルドカード・
    /// IP アドレスの形は断る（IP は [`SanEntry::ip`]）。
    pub fn dns(name: &str) -> Result<Self, String> {
        let trimmed = name.trim().trim_end_matches('.');
        if trimmed.is_empty() || trimmed.len() > 253 {
            return Err(format!("DNS 名 '{name}' の長さが正しくありません"));
        }
        if trimmed.parse::<IpAddr>().is_ok() {
            return Err(format!("'{name}' は IP アドレスです（--ip で指定します）"));
        }
        let ok = trimmed.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        if !ok {
            return Err(format!(
                "DNS 名 '{name}' は使えません（英数字とハイフンのラベルを . でつなぎます。ワイルドカードは不可）"
            ));
        }
        Ok(Self::Dns(trimmed.to_ascii_lowercase()))
    }

    /// IPv4 のアドレスを確かめる（純関数）。0.0.0.0・ブロードキャスト・マルチキャストは断る。
    pub fn ip(text: &str) -> Result<Self, String> {
        let ip: Ipv4Addr = text
            .trim()
            .parse()
            .map_err(|_| format!("'{text}' は IPv4 のアドレスではありません"))?;
        if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
            return Err(format!("IP {ip} は証明書の SAN に使えません"));
        }
        Ok(Self::Ip(ip))
    }
}

/// `prepare-tls` が必ず足すループバックの SAN（`localhost` と `127.0.0.1`。P7b-3、オーナー決定
/// 2026-12-09）。同じ PC の SCADA もループバックの TLS（`tls_listen` が `0.0.0.0` か
/// `127.0.0.1`）で名前を確かめてつなげるように。
pub fn loopback_sans() -> Vec<SanEntry> {
    vec![
        SanEntry::Dns("localhost".to_string()),
        SanEntry::Ip(Ipv4Addr::LOCALHOST),
    ]
}

/// 重複を除いて順を保つ（純関数）。
pub fn dedup_sans(sans: Vec<SanEntry>) -> Vec<SanEntry> {
    let mut out: Vec<SanEntry> = Vec::new();
    for san in sans {
        if !out.contains(&san) {
            out.push(san);
        }
    }
    out
}

/// 作った鍵と証明書（PEM）。鍵は落とすときに消す。
pub struct Identity {
    /// 証明書の PEM（公開してよい）。
    pub cert_pem: String,
    /// 秘密鍵の PKCS#8 の PEM（出力・ログに出さない）。
    pub key_pem: Zeroizing<String>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"<redacted>")
            .finish()
    }
}

fn offset_time(unix: i64) -> Result<time::OffsetDateTime, String> {
    time::OffsetDateTime::from_unix_timestamp(unix)
        .map_err(|_| format!("時刻（{unix}）を証明書の期限にできません"))
}

/// `now_unix` の暦の [`VALIDITY_YEARS`] 年後（同じ月日・時刻。2 月 29 日は 2 月 28 日にする。
/// Hub の `prepare-hub-tls` の `not_after_for` と同じ。純関数）。
pub fn not_after_for(now_unix: i64) -> Result<i64, String> {
    let at = offset_time(now_unix)?;
    let year = at.year() + VALIDITY_YEARS;
    at.replace_year(year)
        .or_else(|_| at.replace_day(28).and_then(|day| day.replace_year(year)))
        .map(|later| later.unix_timestamp())
        .map_err(|_| format!("時刻（{now_unix}）の {VALIDITY_YEARS} 年後を求められません"))
}

/// 鍵（ECDSA P-256）と自己署名の証明書を作る（モジュール doc「作る物」。乱数は `ring`）。
/// `sans` が空なら断る。
pub fn generate_identity(now_unix: i64, sans: &[SanEntry]) -> Result<Identity, String> {
    use rcgen::{
        CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose, SanType, PKCS_ECDSA_P256_SHA256,
    };
    if sans.is_empty() {
        return Err("証明書の SAN（DNS 名か IP）が 1 つもありません".to_string());
    }
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
        .map_err(|err| format!("鍵を作れませんでした: {err}"))?;
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, COMMON_NAME);
    params.distinguished_name = name;
    params.subject_alt_names = sans
        .iter()
        .map(|san| match san {
            SanEntry::Dns(name) => name
                .clone()
                .try_into()
                .map(SanType::DnsName)
                .map_err(|_| format!("DNS 名 '{name}' を証明書に入れられません")),
            SanEntry::Ip(ip) => Ok(SanType::IpAddress(IpAddr::V4(*ip))),
        })
        .collect::<Result<_, _>>()?;
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.not_before = offset_time(now_unix - BACKDATE_SECS)?;
    params.not_after = offset_time(not_after_for(now_unix)?)?;
    let cert = params
        .self_signed(&key)
        .map_err(|err| format!("証明書を作れませんでした: {err}"))?;
    Ok(Identity {
        cert_pem: cert.pem(),
        key_pem: Zeroizing::new(key.serialize_pem()),
    })
}

/// 証明書（DER 全体）の SHA-256 の指紋。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    /// DER の SHA-256。
    pub fn of_der(der: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        Self(Sha256::digest(der).into())
    }

    /// 大文字の 16 進を `:` で区切る（Hub の `prepare-hub-tls` と同じ書式）。
    pub fn colon_hex(&self) -> String {
        self.0
            .iter()
            .map(|byte| format!("{byte:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }

    /// 大文字の 16 進を区切らずに。
    pub fn plain_hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02X}")).collect()
    }
}

/// 期限から見た今の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Validity {
    /// まだ有効でない（notBefore より前）。
    NotYetValid,
    /// 期限が切れた。
    Expired,
    /// 期限まで [`EXPIRY_WARNING_DAYS`] 日以内（残りの日数、切り捨て）。
    ExpiresSoon { days_left: i64 },
    /// 有効。
    Valid,
}

/// 期限の状態を決める（純関数）。
pub fn validity_at(now_unix: i64, not_before: i64, not_after: i64) -> Validity {
    if now_unix < not_before {
        Validity::NotYetValid
    } else if now_unix > not_after {
        Validity::Expired
    } else if not_after - now_unix <= EXPIRY_WARNING_DAYS * 86_400 {
        Validity::ExpiresSoon {
            days_left: (not_after - now_unix) / 86_400,
        }
    } else {
        Validity::Valid
    }
}

/// 身元の出どころ（期限が近づいたときの更新の案内が変わる）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsOrigin {
    /// 既定の置き場の `tls\` の自己署名（`prepare-tls` が作る）。
    Place,
    /// 設定の `[tls]` で指した管理者の PEM。
    AdminPem,
}

/// 証明書の更新の案内（起動を断る行・起動の警告・稼働中の警告が共通で使う）。置き場の自己署名は
/// `prepare-tls --replace`、管理者の PEM は発行元の手順で置き直す（`prepare-tls` は `[tls]` が
/// あると断るので案内しない）。どちらも SCADA の固定の更新と警報サーバーの再起動が要る。
pub fn renewal_guidance(origin: TlsOrigin) -> String {
    match origin {
        TlsOrigin::Place => concat!(
            "管理者の PowerShell で `banto-alarm-server prepare-tls --replace` で作り直し、",
            "SCADA の固定を新しい指紋に更新してから警報サーバーを再起動します"
        ),
        TlsOrigin::AdminPem => concat!(
            "発行元の手順で証明書と鍵を更新し、設定の `[tls]` の `cert`・`key` の場所に置き直します",
            "（`prepare-tls` は使いません）。SCADA の固定を新しい指紋に更新してから",
            "警報サーバーを再起動します"
        ),
    }
    .to_string()
}

/// 確かめた鍵と証明書（P7b-3 が rustls の `ServerConfig` に渡す）。
#[derive(Clone)]
pub struct CheckedIdentity {
    /// 出どころ。[`inspect_identity`] は `Place` で返し、読んだ側（`place::tls::load_identity`）が
    /// 実際の出どころに直す。
    pub origin: TlsOrigin,
    /// rustls に渡す鍵と証明書（`ResolvesServerCertUsingSni` などに入れる）。
    pub certified_key: Arc<CertifiedKey>,
    /// 証明書の DER。
    pub cert_der: CertificateDer<'static>,
    /// 証明書の指紋。
    pub fingerprint: Fingerprint,
    /// 証明書の SAN（DNS 名・IP。そのほかの種類は含めない）。
    pub sans: Vec<String>,
    /// notBefore（Unix 秒、UTC）。
    pub not_before_unix: i64,
    /// notAfter（Unix 秒、UTC）。
    pub not_after_unix: i64,
    /// 確かめたときの期限の状態。
    pub validity: Validity,
}

impl std::fmt::Debug for CheckedIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckedIdentity")
            .field("fingerprint", &self.fingerprint.colon_hex())
            .field("sans", &self.sans)
            .field("not_before_unix", &self.not_before_unix)
            .field("not_after_unix", &self.not_after_unix)
            .field("validity", &self.validity)
            .finish_non_exhaustive()
    }
}

/// Unix 秒を UTC の `YYYY-MM-DD HH:MM:SS UTC` にする（純関数。Hub の `utc_text` と同じ書式）。
pub fn utc_text(unix: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(at) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
            at.year(),
            u8::from(at.month()),
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        ),
        Err(_) => format!("（Unix 秒 {unix}）"),
    }
}

/// PEM の中の節を全部読む（純関数。読めなければ理由。中身は含めない）。
fn pem_sections(pem: &[u8], label: &str) -> Result<Vec<(SectionKind, Vec<u8>)>, String> {
    <(SectionKind, Vec<u8>)>::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("{label}の PEM を読めません"))
}

fn is_private_key(kind: SectionKind) -> bool {
    matches!(
        kind,
        SectionKind::PrivateKey | SectionKind::RsaPrivateKey | SectionKind::EcPrivateKey
    )
}

/// 証明書の PEM から証明書の DER を取り出す（節がちょうど 1 つで証明書。純関数）。
pub fn parse_single_certificate(cert_pem: &[u8]) -> Result<CertificateDer<'static>, String> {
    let sections = pem_sections(cert_pem, "証明書")?;
    if sections.iter().any(|(kind, _)| is_private_key(*kind)) {
        return Err("証明書のファイルに秘密鍵が入っています".to_string());
    }
    match sections.as_slice() {
        [(SectionKind::Certificate, der)] => Ok(CertificateDer::from(der.clone())),
        [] => Err("証明書の PEM に証明書がありません".to_string()),
        [_] => Err("証明書の PEM の中身が証明書ではありません".to_string()),
        many => Err(format!(
            "証明書の PEM に入っているのがちょうど 1 つではありません（{} 個。連鎖や複数の証明書は使えません）",
            many.len()
        )),
    }
}

/// 鍵の PEM から秘密鍵を取り出す（節がちょうど 1 つで秘密鍵。純関数）。
fn parse_single_key(key_pem: &[u8]) -> Result<PrivateKeyDer<'static>, String> {
    let mut sections = pem_sections(key_pem, "秘密鍵")?;
    if sections.len() != 1 {
        // 中身は消してから理由を返す。
        for (_, der) in &mut sections {
            zeroize::Zeroize::zeroize(der);
        }
        return Err(format!(
            "秘密鍵の PEM に入っているのがちょうど 1 つではありません（{} 個）",
            sections.len()
        ));
    }
    let (kind, der) = sections.pop().expect("1 つある");
    match kind {
        SectionKind::PrivateKey => Ok(PrivatePkcs8KeyDer::from(der).into()),
        SectionKind::RsaPrivateKey => Ok(PrivatePkcs1KeyDer::from(der).into()),
        SectionKind::EcPrivateKey => Ok(PrivateSec1KeyDer::from(der).into()),
        _ => {
            let mut der = der;
            zeroize::Zeroize::zeroize(&mut der);
            Err("秘密鍵の PEM の中身が秘密鍵ではありません".to_string())
        }
    }
}

/// 鍵と証明書が対になっているかだけを確かめる（期限・用途は見ない。純関数）。
/// `prepare-tls` が前回の途中で残った一時ファイルの対を見分けるため。
pub fn keys_pair(cert_pem: &[u8], key_pem: &[u8]) -> Result<(), String> {
    certified_key(cert_pem, key_pem).map(|_| ())
}

fn certified_key(cert_pem: &[u8], key_pem: &[u8]) -> Result<CertifiedKey, String> {
    let cert = parse_single_certificate(cert_pem)?;
    let key = parse_single_key(key_pem)?;
    let provider = rustls::crypto::ring::default_provider();
    let signing = provider.key_provider.load_private_key(key).map_err(|_| {
        "秘密鍵を読めません（RSA・ECDSA P-256/P-384・Ed25519 のどれかの鍵）".to_string()
    })?;
    let certified = CertifiedKey::new(vec![cert], signing);
    certified.keys_match().map_err(|err| match err {
        rustls::Error::InconsistentKeys(rustls::InconsistentKeys::KeyMismatch) => {
            "秘密鍵と証明書が対になっていません".to_string()
        }
        rustls::Error::InconsistentKeys(_) => {
            "秘密鍵と証明書が対になっているかを確かめられません".to_string()
        }
        _ => "証明書（DER）を読めません".to_string(),
    })?;
    Ok(certified)
}

/// 鍵と証明書を確かめる（モジュール doc「確かめること」。純関数）。通らなければ理由の文言
/// （入力の中身は含めない）。期限は断らずに [`CheckedIdentity::validity`] で返す。
pub fn inspect_identity(
    cert_pem: &[u8],
    key_pem: &[u8],
    now_unix: i64,
) -> Result<CheckedIdentity, String> {
    use x509_cert::der::Decode;
    use x509_cert::ext::pkix::name::GeneralName;
    use x509_cert::ext::pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAltName};

    let certified = certified_key(cert_pem, key_pem)?;
    let cert_der = certified
        .end_entity_cert()
        .map_err(|_| "証明書がありません".to_string())?
        .clone()
        .into_owned();
    let cert = x509_cert::Certificate::from_der(cert_der.as_ref())
        .map_err(|_| "証明書（DER）を読めません".to_string())?;
    let tbs = cert.tbs_certificate();
    let secs = |at: x509_cert::time::Time| i64::try_from(at.to_unix_duration().as_secs());
    let (Ok(not_before), Ok(not_after)) = (
        secs(tbs.validity().not_before),
        secs(tbs.validity().not_after),
    ) else {
        return Err("証明書の有効期間を読めません".to_string());
    };
    match tbs.get_extension::<BasicConstraints>() {
        Ok(Some((_, constraints))) if constraints.ca => {
            return Err("証明書が CA の証明書です（CA:TRUE。leaf の証明書を使います）".to_string())
        }
        Ok(_) => {}
        Err(_) => return Err("証明書の Basic Constraints を読めません".to_string()),
    }
    let server_auth = x509_cert::der::asn1::ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1");
    match tbs.get_extension::<ExtendedKeyUsage>() {
        Ok(Some((_, usage))) if !usage.0.contains(&server_auth) => {
            return Err("証明書の用途（EKU）に serverAuth がありません".to_string())
        }
        Ok(_) => {}
        Err(_) => return Err("証明書の用途（EKU）を読めません".to_string()),
    }
    match tbs.get_extension::<KeyUsage>() {
        Ok(Some((_, usage))) if !usage.digital_signature() => {
            return Err("証明書の Key Usage に digitalSignature がありません".to_string())
        }
        Ok(_) => {}
        Err(_) => return Err("証明書の Key Usage を読めません".to_string()),
    }
    let mut sans = Vec::new();
    match tbs.get_extension::<SubjectAltName>() {
        Ok(Some((_, names))) => {
            for name in &names.0 {
                match name {
                    GeneralName::DnsName(dns) => sans.push(format!("DNS:{}", dns.as_str())),
                    GeneralName::IpAddress(ip) => match ip.as_bytes() {
                        [a, b, c, d] => sans.push(format!("IP:{}", Ipv4Addr::new(*a, *b, *c, *d))),
                        bytes if bytes.len() == 16 => {
                            let mut octets = [0u8; 16];
                            octets.copy_from_slice(bytes);
                            sans.push(format!("IP:{}", std::net::Ipv6Addr::from(octets)));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        Ok(None) => {}
        Err(_) => return Err("証明書の SAN を読めません".to_string()),
    }
    if sans.is_empty() {
        return Err(
            "証明書の SAN に DNS 名も IP もありません（クライアントが名前を確かめられません）"
                .to_string(),
        );
    }
    Ok(CheckedIdentity {
        origin: TlsOrigin::Place,
        fingerprint: Fingerprint::of_der(cert_der.as_ref()),
        cert_der,
        certified_key: Arc::new(certified),
        sans,
        not_before_unix: not_before,
        not_after_unix: not_after,
        validity: validity_at(now_unix, not_before, not_after),
    })
}

/// 確かめた身元を利用者に出す行（指紋 2 通り・SAN・期限・期限の状態）。
pub fn identity_lines(identity: &CheckedIdentity) -> Vec<String> {
    let mut lines = vec![
        format!(
            "SHA-256 の指紋（DER）: {}",
            identity.fingerprint.colon_hex()
        ),
        format!(
            "SHA-256 の指紋（区切りなし）: {}",
            identity.fingerprint.plain_hex()
        ),
        format!("SAN: {}", identity.sans.join(", ")),
        format!(
            "有効期間: {} 〜 {}",
            utc_text(identity.not_before_unix),
            utc_text(identity.not_after_unix)
        ),
    ];
    lines.push(match identity.validity {
        Validity::Valid => "期限: 有効".to_string(),
        Validity::ExpiresSoon { days_left } => format!(
            "期限: あと {days_left} 日で切れます（prepare-tls --replace で作り直し、SCADA の固定を更新します）"
        ),
        Validity::Expired => {
            "期限: 切れています（prepare-tls --replace で作り直し、SCADA の固定を更新します）"
                .to_string()
        }
        Validity::NotYetValid => {
            "期限: まだ有効になっていません（この PC の時計を確かめます）".to_string()
        }
    });
    lines
}

#[cfg(test)]
mod tests;
