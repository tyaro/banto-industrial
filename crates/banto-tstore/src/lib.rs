//! banto-tstore: I3a 時系列ストレージ (docs/plan.md I3, docs/chronogazer/recorder-requirements.md
//! §3.4 "保存・保持", §8 "時系列スキーマ" 未決事項の解決).
//!
//! **日次ファイル + スキーマ凍結**方式（2026-07-12 決定）: 1つのデータ
//! ファイル（SQLite）は作成された瞬間にスキーマが確定し、以後は
//! 変更されない。収集グループ/タグの構成が変わったら既存ファイルを
//! `ALTER` するのではなく、新しい連番ファイルへローテーションする
//! （[`config`] モジュールの `StoreConfig` がそのスナップショット）。
//!
//! **壁時計を正とする upsert**（2026-08-08 決定、docs/improvement-plan.md
//! H4）: `samples_<n>` への書き込みは `ptime` の重複を `INTEGER PRIMARY KEY`
//! 違反として拒否するのではなく、`ON CONFLICT(ptime) DO UPDATE` で常に
//! 最新の `append` 呼び出しを勝たせる（[`writer`] モジュールドキュメントの
//! 「Wall-clock-wins upsert on a `ptime` collision」節に詳細）。時計逆行
//! （NTP 補正・手動修正）後の書き込みは、その時刻に既にある過去データを
//! 上書きする。単調化クランプは行わない - 壁時計が返す `ptime_ms` を
//! そのまま信頼する。
//!
//! ## この crate が意図的に依存しないもの
//!
//! **`banto-tags`（タグレジストリ）**: [`config::StoreConfig`] は
//! `banto_tags::Tag`/`CollectionGroup` を直接受け取らない、完全に独立した型。
//! 各データファイルは自分の `tstore_meta`/`tstore_groups`/`tstore_columns`
//! テーブルだけでタグ↔列の対応を説明できる（自己記述的。詳細は
//! `schema.rs` のモジュールドキュメント参照）ので、後続の I4（クエリ層）は
//! レジストリ DB に接続しなくてもファイル単体を解釈できる。`StoreConfig` を
//! `banto_tags` の行から組み立てるのは I3b（収集エンジン）の責務。
//!
//! **`banto-core`/`banto-storage`**: `banto-tags`/`banto-plc` と違い、この
//! crate は CRUD エンティティでも Tauri/REST 境界を跨ぐ資源でもない低レベルな
//! ストレージエンジンなので、`banto_core::BantoError` ではなく自前の
//! [`error::TstoreError`] を持つ（`banto-plc::PlcError` と同じ判断。詳細は
//! `error.rs` のモジュールドキュメント参照）。
//!
//! ## モジュール構成
//!
//! [`config`][]: [`config::StoreConfig`]/[`config::GroupConfig`]/
//! [`config::TagColumn`] - ファイル生成に使う構成スナップショット。
//!
//! [`date`][]: [`date::LocalDate`] - ローカル暦日と UTC epoch ms の
//! 相互変換（純粋な整数演算、依存クレートなし）。
//!
//! [`clock`][]: [`clock::Clock`] trait - ローテーション判定の「今」を注入
//! 可能にする（本番用 [`clock::SystemClock`]、テスト用
//! [`clock::ManualClock`]）。
//!
//! [`schema`][]: ファイル名の生成/解析、テーブル DDL、メタデータの読み書き -
//! [`writer::TsWriter`]/[`reader::TsReader`] 共通の土台。
//!
//! [`meta`][]: 読み戻したメタデータの形（[`meta::GroupMeta`]/
//! [`meta::ColumnMeta`]）。
//!
//! [`writer`][]: [`writer::TsWriter`] - 追記・バッファリング・自動
//! ローテーション。
//!
//! [`staged`]: 未公開の作業領域へ確定行と付随記録を一括出力する。
//! 通常の追記と異なり、同じグループ内で記録時刻が重複したら拒否する。
//!
//! [`reader`][]: [`reader::TsReader`] - 1ファイル単位の最小限の読み出し
//! （範囲クエリ・間引きは I4 の仕事）。
//!
//! [`files`][]: [`files::list_data_files`]/[`files::prune_files`] -
//! データディレクトリ単位の列挙・保持期限削除。[`files::plan_prune`] は
//! `prune_files` と同じ削除判定をファイルに触れずに返すプレビュー
//! （banto-hub T19 S2-d、UX-39）。
//!
//! [`place`][]: [`place::DataPlace`] - 書き手の置き場。パスか、握ったフォルダ
//! （`banto_safe_root::root::ManagedDir`。日付ファイルの本体・`-wal`・`-shm` を握ったまま
//! 開き、列挙・保持期間の削除も握ったハンドル基準。#623 PR4。ChronoGazer のサービスが使う）。
//!
//! [`findable`][]: 記録時刻とファイル日付の契約（#424、2026-09-24 オーナー
//! 決定）。[`findable::ptime_is_findable_in`] は「その時刻の行をその日付の
//! ファイルに置けば、その時刻を含むどの検索範囲でも読み出し側
//! （`banto-tsquery`）のファイル選択から漏れない」の述語で、
//! [`writer::TsWriter::append`] はこれが偽の行を拒否する。読み出し側の候補
//! ファイル選び（[`findable::candidate_date_range`]）と保持期間の削除
//! （[`files::prune_files`]）はこの契約に依存する。
//!
//! 読取りと保存を分ける呼び手（`banto-collect`）のための口は [`writer`] のモジュール doc
//! 「列を挟む書き手」: 行き先の日付を渡す [`writer::TsWriter::append_queued`]、書き手のロックを
//! 待たずに読める確定の状態 [`writer::TsWriter::save_status`]、書き手の外で持つ日付を写す
//! [`writer::TsWriter::with_held_dates`]。
//!
//! [`error`][]: [`error::TstoreError`]。

pub mod clock;
pub mod config;
pub mod date;
pub mod error;
pub mod files;
pub mod findable;
pub mod meta;
pub mod place;
pub mod reader;
pub mod schema;
pub mod staged;
#[cfg(test)]
pub(crate) mod test_support;
pub mod writer;

pub use clock::{Clock, ManualClock, RunningClock, SystemClock};
pub use config::{GroupConfig, StoreConfig, TagColumn, MAX_TAGS_PER_GROUP};
pub use date::LocalDate;
pub use error::TstoreError;
pub use files::{
    list_data_files, parse_data_file_info, plan_prune, plan_prune_candidates, prune_files,
    DataFileInfo, PruneReport,
};
pub use findable::{candidate_date_range, ptime_is_findable_in, MAX_OFFSET_PAD_MS};
pub use meta::{ColumnMeta, GroupMeta};
pub use place::{
    evacuated_name, parse_evacuated_name, prune_managed_files_with, DataPlace, PruneAction,
    ReadOnlyFile, EVACUATED_INFIX,
};
pub use reader::{Sample, TsReader, TsSnapshot};
pub use writer::{
    HeldDates, QueuedRow, TsWriter, WriterOptions, WriterSaveStatus, WriterStatusHandle,
};
