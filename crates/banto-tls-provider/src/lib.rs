//! TLS の暗号の実装（rustls の `CryptoProvider`）を選ぶ、たった 1 か所。
//!
//! # なぜ 1 か所に寄せるか
//!
//! rustls 0.23.48 から `rustls::crypto::ring::default_provider()` は非推奨になった。
//! 呼び出しが各 crate に散らばっていると、`-D warnings` の clippy が落ちるたびに
//! 全部を直すことになり、実装を替えるときにも取りこぼす。呼び出しはここの
//! [`ring_provider`] だけにし、`#[allow(deprecated)]` もこの 1 行にだけ付ける。
//!
//! # ring を続ける理由
//!
//! この版では暗号の実装を変えない。非推奨の理由は「ring は耐量子暗号に対応しない」
//! ことで、安全上の欠陥の告知ではない。実装を変えるときは（例えば aws-lc-rs へ）、
//! 依存・ビルド（Windows 向けの C 部品）・配布物への影響を見たうえでここを直す。
//!
//! # 鍵交換の優先順
//!
//! rustls の既定に従う。0.23.48 から P-384、X25519、P-256 の順
//! （テスト `kx_group_order_follows_rustls_default` が固定する）。

use rustls::crypto::CryptoProvider;

/// Banto の TLS が使う暗号の実装（ring）。
#[must_use]
pub fn ring_provider() -> CryptoProvider {
    #[allow(deprecated)]
    rustls::crypto::ring::default_provider()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    /// 上流が既定の鍵交換の並びを変えたときに気づくための試験。
    /// 変わったら、挙動の変化を確かめたうえでここの期待を直す。
    #[test]
    fn kx_group_order_follows_rustls_default() {
        let names: Vec<NamedGroup> = ring_provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(
            names,
            vec![
                NamedGroup::secp384r1,
                NamedGroup::X25519,
                NamedGroup::secp256r1
            ]
        );
    }
}
