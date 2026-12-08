//! 履歴の id と session id（ランダムな UUID v4 の形の文字列）。
//!
//! 新しい crate（`uuid`）を足さず、Hub・ChronoGazer がすでに使う `getrandom` で 16
//! バイトを作って UUID v4 の書式にする。イベントの id（UUID v7、時刻順）は P3 で足す。

/// ランダムな UUID v4（小文字・ハイフン区切り）。OS の乱数が取れなければ `Err`。
pub(crate) fn random_uuid_v4() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    // RFC 9562 §5.4: 版 4・変種 10。
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_has_the_uuid_v4_shape_and_differs_each_time() {
        let a = random_uuid_v4().unwrap();
        let b = random_uuid_v4().unwrap();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(parts[2].starts_with('4'));
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
    }
}
