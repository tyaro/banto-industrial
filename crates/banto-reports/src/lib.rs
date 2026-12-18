//! ChronoGazer と SCADA Host が組み込む帳票処理（#1232）。
//!
//! ホストが設定 DB とその移行、履歴と出来事の置き場、操作者の認証・監査を受け持つ。
//! HTTP やデスクトップの入口、プリンターへの送信はここでは扱わない。

pub mod reports;
pub mod revision;
pub mod tag_integration;
