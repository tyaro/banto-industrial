//! 身元を作る・確かめる純関数の試験（全 OS）。

use super::*;

const NOW: i64 = 1_765_238_400; // 2025-12-09 00:00:00 UTC

fn sans() -> Vec<SanEntry> {
    vec![
        SanEntry::dns("Hub-PC").unwrap(),
        SanEntry::ip("192.168.11.5").unwrap(),
    ]
}

/// rcgen で作った任意の形の証明書（自分の鍵で自己署名）。
fn custom(edit: &dyn Fn(&mut rcgen::CertificateParams)) -> (String, String) {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = rcgen::CertificateParams::default();
    params.subject_alt_names = vec![rcgen::SanType::DnsName("hub-pc".try_into().unwrap())];
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.not_before = time::OffsetDateTime::from_unix_timestamp(NOW - 86_400).unwrap();
    params.not_after = time::OffsetDateTime::from_unix_timestamp(NOW + 365 * 86_400).unwrap();
    edit(&mut params);
    let cert = params.self_signed(&key).unwrap();
    (cert.pem(), key.serialize_pem())
}

#[test]
fn a_generated_identity_passes_its_own_checks() {
    let made = generate_identity(NOW, &sans()).unwrap();
    let checked = inspect_identity(made.cert_pem.as_bytes(), made.key_pem.as_bytes(), NOW).unwrap();
    assert_eq!(checked.sans, vec!["DNS:hub-pc", "IP:192.168.11.5"]);
    assert_eq!(checked.validity, Validity::Valid);
    assert_eq!(checked.not_before_unix, NOW - BACKDATE_SECS);
    assert_eq!(checked.not_after_unix, not_after_for(NOW).unwrap());
    assert_eq!(
        checked.fingerprint,
        Fingerprint::of_der(
            parse_single_certificate(made.cert_pem.as_bytes())
                .unwrap()
                .as_ref()
        )
    );
    // 鍵は PKCS#8。
    assert!(made.key_pem.starts_with("-----BEGIN PRIVATE KEY-----"));
    // 鍵の中身は Debug に出ない。
    let debug = format!("{made:?} {checked:?}");
    assert!(!debug.contains(made.key_pem.as_str()), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
    assert!(keys_pair(made.cert_pem.as_bytes(), made.key_pem.as_bytes()).is_ok());
}

#[test]
fn the_fingerprint_is_written_two_ways() {
    let print = Fingerprint([0xAB; 32]);
    assert_eq!(print.plain_hex(), "AB".repeat(32));
    assert_eq!(print.colon_hex(), vec!["AB"; 32].join(":"));
}

#[test]
fn the_validity_is_ten_calendar_years_like_the_hub() {
    // 2024-02-29 12:00:00 UTC → 2034-02-28 12:00:00 UTC。
    assert_eq!(not_after_for(1_709_208_000).unwrap(), 2_024_740_800);
    assert_eq!(utc_text(1_709_208_000), "2024-02-29 12:00:00 UTC");
}

#[test]
fn a_key_that_does_not_pair_is_refused() {
    let a = generate_identity(NOW, &sans()).unwrap();
    let b = generate_identity(NOW, &sans()).unwrap();
    let err = inspect_identity(a.cert_pem.as_bytes(), b.key_pem.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("対になっていません"), "{err}");
    assert!(keys_pair(a.cert_pem.as_bytes(), b.key_pem.as_bytes()).is_err());
}

#[test]
fn the_expiry_is_returned_not_refused() {
    let made = generate_identity(NOW, &sans()).unwrap();
    let check = |at: i64| {
        inspect_identity(made.cert_pem.as_bytes(), made.key_pem.as_bytes(), at)
            .unwrap()
            .validity
    };
    let not_after = not_after_for(NOW).unwrap();
    assert_eq!(check(not_after + 1), Validity::Expired);
    assert_eq!(
        check(not_after - 10 * 86_400),
        Validity::ExpiresSoon { days_left: 10 }
    );
    assert_eq!(
        check(not_after - EXPIRY_WARNING_DAYS * 86_400),
        Validity::ExpiresSoon {
            days_left: EXPIRY_WARNING_DAYS
        }
    );
    assert_eq!(
        check(not_after - EXPIRY_WARNING_DAYS * 86_400 - 1),
        Validity::Valid
    );
    assert_eq!(check(NOW - 2 * BACKDATE_SECS), Validity::NotYetValid);
    let lines = identity_lines(
        &inspect_identity(
            made.cert_pem.as_bytes(),
            made.key_pem.as_bytes(),
            not_after + 1,
        )
        .unwrap(),
    );
    assert!(
        lines.iter().any(|l| l.contains("切れています")),
        "{lines:?}"
    );
}

#[test]
fn a_ca_certificate_is_refused_but_a_missing_basic_constraints_is_a_leaf() {
    let (cert, key) =
        custom(&|p| p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained));
    let err = inspect_identity(cert.as_bytes(), key.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("CA の証明書"), "{err}");
    let (cert, key) = custom(&|p| p.is_ca = rcgen::IsCa::NoCa);
    inspect_identity(cert.as_bytes(), key.as_bytes(), NOW).unwrap();
}

#[test]
fn a_certificate_without_a_name_or_for_another_use_is_refused() {
    let (cert, key) = custom(&|p| p.subject_alt_names.clear());
    let err = inspect_identity(cert.as_bytes(), key.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("SAN"), "{err}");
    let (cert, key) =
        custom(&|p| p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth]);
    let err = inspect_identity(cert.as_bytes(), key.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("serverAuth"), "{err}");
    let (cert, key) = custom(&|p| p.key_usages = vec![rcgen::KeyUsagePurpose::KeyEncipherment]);
    let err = inspect_identity(cert.as_bytes(), key.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("digitalSignature"), "{err}");
}

#[test]
fn a_p384_key_from_the_administrator_is_accepted() {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["hub.example.local".to_string()]).unwrap();
    params.not_before = time::OffsetDateTime::from_unix_timestamp(NOW - 60).unwrap();
    params.not_after = time::OffsetDateTime::from_unix_timestamp(NOW + 400 * 86_400).unwrap();
    let cert = params.self_signed(&key).unwrap();
    let checked =
        inspect_identity(cert.pem().as_bytes(), key.serialize_pem().as_bytes(), NOW).unwrap();
    assert_eq!(checked.sans, vec!["DNS:hub.example.local"]);
}

#[test]
fn pem_files_must_hold_exactly_one_of_their_kind() {
    let a = generate_identity(NOW, &sans()).unwrap();
    let b = generate_identity(NOW, &sans()).unwrap();
    let two_certs = format!("{}{}", a.cert_pem, b.cert_pem);
    let err = inspect_identity(two_certs.as_bytes(), a.key_pem.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("ちょうど 1 つ"), "{err}");
    let two_keys = format!("{}{}", a.key_pem.as_str(), b.key_pem.as_str());
    let err = inspect_identity(a.cert_pem.as_bytes(), two_keys.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("ちょうど 1 つ"), "{err}");
    let key_in_cert = format!("{}{}", a.cert_pem, a.key_pem.as_str());
    let err = inspect_identity(key_in_cert.as_bytes(), a.key_pem.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("ちょうど 1 つ"), "{err}");
    assert!(!err.contains(a.key_pem.as_str()));
    let err = inspect_identity(a.cert_pem.as_bytes(), a.cert_pem.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("秘密鍵ではありません"), "{err}");
    let err = inspect_identity(b"", a.key_pem.as_bytes(), NOW).unwrap_err();
    assert!(err.contains("証明書がありません"), "{err}");
    let err = inspect_identity(a.cert_pem.as_bytes(), b"not a pem", NOW).unwrap_err();
    assert!(err.contains("ちょうど 1 つ"), "{err}");
}

#[test]
fn san_entries_are_checked_and_normalized() {
    assert_eq!(
        SanEntry::dns("Hub-PC.").unwrap(),
        SanEntry::Dns("hub-pc".into())
    );
    for bad in [
        "",
        "*.example",
        "-a",
        "a_b",
        "10.0.0.1",
        "a..b",
        &"a".repeat(64),
    ] {
        assert!(SanEntry::dns(bad).is_err(), "{bad}");
    }
    assert_eq!(
        SanEntry::ip("10.0.0.1").unwrap(),
        SanEntry::Ip(Ipv4Addr::new(10, 0, 0, 1))
    );
    for bad in ["0.0.0.0", "255.255.255.255", "224.0.0.1", "::1", "pc"] {
        assert!(SanEntry::ip(bad).is_err(), "{bad}");
    }
    let deduped = dedup_sans(vec![
        SanEntry::dns("a").unwrap(),
        SanEntry::dns("A").unwrap(),
        SanEntry::ip("10.0.0.1").unwrap(),
    ]);
    assert_eq!(deduped.len(), 2);
    assert!(generate_identity(NOW, &[]).is_err());
}

#[test]
fn lan_cli_requires_explicit_non_loopback_names_and_adds_loopback() {
    let parse = |args: &str| {
        parse_args(
            &args
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    };
    for bad in [
        "",
        "--replace",
        "--dns localhost --ip 127.0.0.2",
        "--dns",
        "--ip",
        "--dns foo --replace --replace",
        "--dns --replace",
        "--dns foo --key file",
        "--ip 0.0.0.0",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    let options =
        parse("--dns HUB-PC --dns hub-pc --ip 192.168.11.5 --replace --dns localhost").unwrap();
    assert!(options.replace);
    assert_eq!(options.sans, [loopback_sans(), sans()].concat());
    let made = generate_identity(NOW, &options.sans).unwrap();
    let validate = |at| validate_identity(made.cert_pem.as_bytes(), made.key_pem.as_bytes(), at);
    let id = validate(NOW).unwrap();
    assert_eq!(
        id.sans,
        [
            "DNS:localhost",
            "IP:127.0.0.1",
            "DNS:hub-pc",
            "IP:192.168.11.5"
        ]
    );
    assert!(validate(id.not_after_unix + 1).is_err());
    assert!(validate(id.not_before_unix - 1).is_err());
    assert!(matches!(
        validate(id.not_after_unix - 30 * 86400).unwrap().validity,
        Validity::ExpiresSoon { days_left: 30 }
    ));
    for bad in [
        format!("{}-----BEGIN X-----\nYWJj\n-----END X-----", made.cert_pem),
        format!("{}{}", made.cert_pem, " ".repeat(MAX_PEM_BYTES)),
    ] {
        assert!(validate_identity(bad.as_bytes(), made.key_pem.as_bytes(), NOW).is_err());
    }
}
