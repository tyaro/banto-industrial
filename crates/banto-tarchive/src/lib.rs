//! banto-tarchive: ヒストリアンの 2 段目（締めた日の書き出し）の共通部品
//! （docs/historian/historian-archive-design.md、#1306）。
//!
//! 1 段目の banto-tstore（SQLite の 1 日 1 ファイル）は置き換えず、締めた日のファイルを
//! 変わらないファイル（Parquet と集計）へ書き出して年単位で残す。この crate は、その書き出しを
//! **安全に使う・作り直す・元を消す**ための約束を型と純関数で持つ。Hub と ChronoGazer の
//! どちらからも使える形にするが、有効にするのは ChronoGazer だけ（設計書 §3 D6）。
//!
//! ## いま入っているもの（設計書 §12 の段 1 の骨組み。2026-12-06）
//!
//! - [`source`][]: 元（tstore のファイル 1 つ）の指し方。**ファイル名と id の組**で見分け、
//!   同じ名前で作り直されたファイルを別の元として扱う（§7）。「後から書かれた方」の順序
//!   （[`cmp_write_order`]）。
//! - [`manifest`][]: 完了の印の型と JSON（§4.3）。元 1 つ × 世代 1 つにつき 1 つ。
//! - [`naming`][]: 置き場と名前の規則（§4.2。世代・元の id が名前に入る）。
//! - [`verify`][]: 印の妥当性（一覧の全部のファイルがあり大きさが合うか。§4.2）。
//! - [`dir`][]: 置き場のフォルダの抽象 [`ArchiveDir`]（段 3 ①b-1、§12 の 3）。この crate の
//!   ファイルの操作は全部これを通す。名前は 1 要素だけ・改名は置き換えない。パスの実装
//!   [`PathDir`]（デスクトップ版）。サービスの握ったフォルダ（`banto-safe-root` の `ManagedDir`）の
//!   実装は呼ぶ側（chronogazer-core）が足す。
//! - [`publish`][]: 一時の名前 → 改名 → 最後に印、の順序と、印の読み込み（§4.3）。
//! - [`route`][]: 元ごとの読み分け「2 段目 / 1 段目 / 欠測」（§6）と、tstore のファイルを
//!   消してよいかの判定（§8）。
//! - [`overlap`][]: 同じ日の元どうしの時刻の重なりの検出（§7。範囲は閉区間）。
//! - [`raw_parquet`][]: 生の値の Parquet の書き出し（横持ち・zstd・自分で意味を語る key-value の
//!   メタデータ。§4.2）と、ハッシュの作り方（成果物はファイルのバイト列の SHA-256、古い元の中身の
//!   ハッシュは読んだ行から作る。§4.3）。
//! - [`aggregate`][]: 1 分と 1 時間の集計の書き出し（段 2a、§5。UTC の epoch にそろえた区間 ×
//!   列ごとの件数・最小・最大・和・最初・最後、bool は 1 の数と区間の中の切り替わり。縦持ち）と、
//!   生の値と集計を同じ行の流れから書く [`GroupWriter`]。
//! - [`rollup`][]: 集計の読み出しの合わせ方（段 2b ③a、§5）。1 つのタグの集計の行を区間・
//!   ファイル・グループをまたいで合わせ、継ぎ目（前の行の最後 → 次の行の最初）を後の区間に載せ、
//!   記録計の設定の積算（率・リングカウンタ）を数値の行にだけ当てる純関数 [`roll_up`]。
//! - [`agg_read`][]: 集計の Parquet の読み込み（段 2b ③b、§5）。1 つのタグ（`tag_key`）の行を
//!   ファイルのメタデータの周期・型付きで読み、読む範囲の前の値をファイルをさかのぼって探し、
//!   [`roll_up`] に渡す（[`read_rollup`]）。印の項目から大きさ・ハッシュを確かめて全部のタグを 1 回で
//!   読む [`visit_agg_tags`] は banto-tsquery のトレンドの間引き（§12 の読み出し ③b-1）が使う。
//! - [`raw_read`][]: 生の値の Parquet の読み込み（段 3 ③b-2。大きさ・ハッシュを確かめてから、時刻の区間に
//!   入る行を予算の範囲で [`RawRow`] に読む）。タグを選んで読む [`read_raw_tags`] は banto-tsquery の
//!   期間の読み出し（§12 の読み出し ①）が使う。
//! - [`correction`][]: 時刻の重なる区間の補正の集計（段 3 ③a、§7）。重なりでつながった元の組と
//!   重なる区間（[`plan_corrections`]）、生の値の突き合わせ（[`merge_rows`]。同じ時刻は後から
//!   書かれた元の行）、桶の単位に広げた補正の集計の書き出し（[`write_correction`]）。
//! - [`correction_manifest`][]: 補正の印（[`CorrectionManifest`]。組の全部の元の id・版・範囲と
//!   重なる区間）と、有効の判定（[`correction_validity`]。版の変化・元の消失・新しく加わった元で
//!   無効）。
//! - [`agg_route`][]: 集計の読み分け（[`route_aggregate`]。桶ごとに元ごとの集計・補正の集計・
//!   生の値から集計し直す、のどれか）。
//!
//! 集計にはカウンタ用の列（`rise`・`falls`・`fall_sum`）がある。時間で重み付けした平均は持たず
//! （オーナー決定）、有効な時間・オンの時間・積分は読む側が `count`・`ones`・`sum` と周期から出す。
//! 締める処理と保持の削除・ChronoGazer の読み出しへの配線は段 3・4（補正の集計を締める処理から
//! 作る配線は段 3 ③b）。
//!
//! ## 決めた約束
//!
//! - **元の見分け**: ファイル名と id が両方同じときだけ同じ元。id の無い古いファイル（`None`）と
//!   id のあるファイルは、名前が同じでも別の元。
//! - **有効な印**（[`route::valid_manifest`]）: 同じ元の印で、一覧のファイルがそろっていて、
//!   tstore のファイルが残っていれば今の版と一致するもの。読み分けと保持の判定は同じ述語を使う。
//!   複数の世代が有効なら世代の大きい方。
//! - **世代**: 作り直しは新しい世代として別の名前で書き、書き終えた世代（印のある世代）は
//!   二度と変えない。印は世代ごとに 1 つ残り、「印が指す世代を替える」は、世代の大きい有効な
//!   印を使うことで表す（1 つの印を書き換えない）。古い世代は、そろった新しい世代ができて 30 日
//!   たったら消す（[`cleanup`]。段 3 ④）。
//! - **時刻**: どれも tstore と同じ UTC の epoch ms（`i64`）。`ptime` の範囲は**閉区間**
//!   （[`overlap`]）。
//! - **互換**: 印の形式の版（[`MANIFEST_FORMAT_VERSION`]）が違う印・項目の欠けた印・知らない
//!   項目のある印は読み込みで断る。旧い形は受けない。
//!
//! ## この crate が意図的に依存しないもの
//!
//! **`banto-tstore`**: 判断の入力（ファイル名・id・今の版・`created_at_ms`・グループごとの
//! `ptime` の最小と最大）は、呼ぶ側が tstore から読んで [`TstoreFile`]・[`SourceSpans`] として
//! 渡す。純関数の部分に sqlx・tokio を持ち込まず、試験も表だけで書ける。tstore のファイル名の
//! 形（`YYYYMMDD-NNN.sqlite3`）だけは [`source::parse_source_file_name`] が同じ規則で読む
//! （tstore の `schema.rs` の `parse_data_file_name` と合わせる）。
//!
//! 行の読み出しも呼ぶ側の仕事: tstore の `ColumnMeta`・`GroupMeta`・`Sample` を
//! [`RawColumn`]・[`RawGroup`]・[`RawRow`] に写して、同じ行の塊を [`GroupWriter`]（生の値と
//! 集計）と [`ContentHasher`] に渡す（スナップショットを 1 回読むだけ）。
//!
//! **`banto-safe-root`**: サービス版の置き場は握ったハンドルでしか触れないが、この crate は
//! [`ArchiveDir`] だけを知り、握ったフォルダの実装は呼ぶ側が持つ（Windows の API と ACL の判断を
//! 持ち込まず、試験もパスの実装で書ける）。
//!
//! **ハッシュの作り方**: 印（[`manifest`]）はハッシュを文字列として運ぶだけで、作り方は
//! [`raw_parquet`] が決める。検査は [`verify::ArtifactHasher`] で外から渡す（同じ作り方の
//! [`FileSha256`]）。

pub mod agg_read;
pub mod agg_route;
pub mod aggregate;
pub mod cleanup;
pub mod correction;
pub mod correction_manifest;
pub mod dir;
pub mod manifest;
pub mod naming;
pub mod overlap;
pub mod publish;
pub mod raw_parquet;
pub mod raw_read;
pub mod rollup;
pub mod route;
pub mod source;
pub mod verify;

pub use agg_read::{
    find_prev_value, last_value_before, read_agg_pieces, read_rollup, visit_agg_tags, AggFileRead,
    AggFileRef, AggReadError, AggVisit,
};
pub use agg_route::{route_aggregate, AggRouteError, AggSegment, AggTier};
pub use aggregate::{
    bucket_ms_of, bucket_start, is_bool_data_type, temp_artifact_name, AggFileMetadata,
    AggPieceBuilder, AggregateArtifacts, AggregateWriter, GroupArtifacts, GroupWriter,
    AGG_FORMAT_VERSION, AGG_METADATA_KEY, BOOL_DATA_TYPES, HOUR_MS, MINUTE_MS,
};
pub use cleanup::{
    markers_to_read, parse_generation_file_name, plan_generation_cleanup, GenerationFileName,
    GenerationKey, GenerationRemoval, MarkerSummary, OLD_GENERATION_RETENTION_MS,
};
pub use correction::{
    covered_buckets, merge_rows, plan_corrections, write_correction, CorrectionError,
    CorrectionInput, CorrectionPlan, MergedRows, SourceRows,
};
pub use correction_manifest::{
    correction_validity, CorrectionInvalid, CorrectionManifest, CorrectionSource, CurrentVersion,
    KnownSource, TimeInterval, CORRECTION_FORMAT_VERSION,
};
pub use dir::{is_plain_name, ArchiveDir, ArchiveFile, PathDir};
pub use manifest::{
    ArtifactEntry, ArtifactKind, GroupSpan, Manifest, ManifestError, SourceVersion,
    MANIFEST_FORMAT_VERSION,
};
pub use overlap::{find_overlaps, Overlap, SourceSpans};
pub use publish::{
    ensure_archive_dir, next_correction_generation, next_generation, open_archive_dir,
    publish_correction, publish_event_generation, publish_generation, publish_steps,
    read_correction, read_manifest, resync_archive_dir, PublishError, PublishStep,
    ReadManifestError,
};
pub use raw_parquet::{
    file_column_names, sha256_hex_of, ContentHasher, FileSha256, RawColumn, RawColumnMetadata,
    RawFileMetadata, RawGroup, RawGroupMetadata, RawParquetError, RawParquetWriter, RawRow,
    WrittenArtifact, RAW_FORMAT_VERSION, RAW_METADATA_KEY,
};
pub use raw_read::{
    peek_raw_group, read_raw_rows, read_raw_tags, visit_raw_tags, RawRead, RawReadError, RawVisit,
};
pub use rollup::{
    is_numeric_data_type, roll_up, rollup_bucket_start, AggPiece, Integration, PrevValue,
    RolledBucket, RollupError, RollupSpec, STRING_DATA_TYPE,
};
pub use route::{
    may_delete_tstore_file, route_sources, valid_manifest, ExcludedTagTier, SourceRoute, Tier,
    TstoreFile,
};
pub use source::{cmp_write_order, SourceDate, SourceRef, SourceRefError};
pub use verify::{
    ArtifactHasher, ArtifactProbe, CheckError, CheckedCorrection, CheckedManifest, DirProbe,
    FilesState, Incomplete,
};
