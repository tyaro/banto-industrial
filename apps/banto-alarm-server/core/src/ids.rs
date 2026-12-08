//! 履歴の id と session id（ランダムな UUID v4 の形の文字列）。
//!
//! 新しい crate（`uuid`）を足さず、Hub・ChronoGazer がすでに使う `getrandom` で 16
//! バイトを作って UUID v4 の書式にする。イベントの id（UUID v7、時刻順。設計 §7.1）も
//! 同じく `getrandom` で作る（P3a）。

/// 16 バイトを UUID の書式（小文字・ハイフン区切り）にする。
fn format_uuid(bytes: &[u8; 16]) -> String {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// UUID v7（RFC 9562 §5.7）: 先頭 48 bit が UNIX エポックからのミリ秒、残りはランダム。
/// イベントの id と occurrence の id に使う。同じミリ秒の中の並びは保証しない（並びは
/// `events.seq` と Engine の順の鍵で持つ）。負の時刻は 0 にする。
pub(crate) fn uuid_v7(unix_ms: i64) -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes[6..])?;
    let ms = u64::try_from(unix_ms).unwrap_or(0) & 0xffff_ffff_ffff;
    bytes[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    // 版 7・変種 10。
    bytes[6] = (bytes[6] & 0x0f) | 0x70;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_uuid(&bytes))
}

/// ランダムな UUID v4（小文字・ハイフン区切り）。OS の乱数が取れなければ `Err`。
pub(crate) fn random_uuid_v4() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
    // RFC 9562 §5.4: 版 4・変種 10。
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(format_uuid(&bytes))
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

    #[test]
    fn the_v7_id_carries_the_milliseconds_and_the_version() {
        let ms = 0x0193_a1b2_c3d4_i64;
        let a = uuid_v7(ms).unwrap();
        let b = uuid_v7(ms).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("0193a1b2-c3d4-7"), "{a}");
        let parts: Vec<&str> = a.split('-').collect();
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
        // 時刻が進めば文字列の順も進む。
        assert!(uuid_v7(ms + 1).unwrap() > a);
    }
}
