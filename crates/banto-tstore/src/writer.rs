//! [`TsWriter`]: the append/flush/rotate side of one data-file series.
//!
//! ## Buffering, without a background task
//!
//! `append`/`flush`/`close` are the only places buffered rows ever move -
//! there is no `tokio::spawn`ed timer flushing on a schedule. Instead,
//! [`WriterOptions::flush_interval_ms`]/`max_buffered_rows` are checked
//! inline at the end of every `append` call (`Inner::maybe_flush`): if
//! either threshold is crossed, that same `append` call performs the flush
//! before returning. This keeps the crate's dependency footprint down (no
//! `tokio` "rt"/"time" features - see `Cargo.toml`'s comment) and keeps
//! flush timing fully deterministic under an injected [`crate::clock::Clock`]
//! for tests; the trade-off, spelled out here rather than left implicit, is
//! that if a group's collection period is *slower* than
//! `flush_interval_ms`, the last buffered row(s) for that group sit
//! unflushed until the next `append` (any group) or an explicit `flush()`/
//! `close()` - acceptable because every real collection group in this
//! product polls continuously (recorder-requirements.md §3.1: 100ms-60s
//! periods, never "occasionally"), so there is always another `append`
//! along shortly, and `close()` always flushes on the way out regardless.
//!
//! ## Rotation
//!
//! Two distinct triggers, both funnelled through the same
//! [`resolve_file`] helper so "reuse if the on-disk config hash matches,
//! otherwise create the next `-NNN`" is one code path:
//!
//! - **Local-midnight rollover** (`Inner::rotate_if_needed`, checked at the
//!   top of every `append`): driven by [`crate::clock::Clock::now_ms`] - the
//!   *wall-clock* "now" at the moment `append` is called, not the sample's
//!   own `ptime_ms` argument. This is what makes rotation deterministically
//!   testable via [`crate::clock::ManualClock`] independent of whatever
//!   `ptime_ms` values a test happens to pass.
//! - **Config change** (`TsWriter::open`/`open_with_options` only): a
//!   *new* `TsWriter` instance for the same day with a different
//!   [`crate::config::StoreConfig`] gets the next `-NNN` for today rather
//!   than reusing/overwriting the previous one - mid-session config changes
//!   are not auto-detected by an already-open `TsWriter` (design: "構成変更
//!   時は再 open で連番ローテーション" - the caller is expected to open a
//!   fresh writer after a config change, not mutate one in place).
//!
//! ### 切り替えの flush が失敗している間（#542）
//!
//! 日付が変わって切り替えるとき、前の日付の行の flush が失敗すると（ディスク
//! いっぱい・ロックなど）、ライターは前の日付のファイルを開いたまま、その
//! 日付の行を残す（#538）。その間に来た新しい日付の行も捨てずに、**行き先の
//! 日付ごとに分けて**バッファに溜める（`Inner::buffers`）。このとき `append`
//! は行を溜めたうえで、切り替えの失敗を `Err` で返す。行が失われたという
//! 意味ではなく、収集側（`banto-collect` の書き込み失敗の記録・イベント）に
//! 「書けていない」状態を伝え続けるため。次の `append`（や `flush`/`close`）
//! が切り替えからやり直し、前の日付が書けた時点で、溜めた日付を古い順に、
//! 日付ごとにそのファイルへ切り替えながら書き、最後に時計の日付のファイルを
//! 開いたままにする。日付の中の行の順序は変わらない。溜める量は全日付を
//! 通して #538 のセル数の上限に含め、超えたら全日付を通して `ptime` の古い
//! 行から捨てて [`TsWriter::dropped_rows`] に数える。保持期間の削除
//! （[`TsWriter::prune_files`]）は、未書き込みの行がある日付をすべて消さない。
//! `close` の最後の flush も失敗したら、書けなかった行を同じカウンタに足して
//! ログへ出す。
//!
//! ## 列を挟む書き手（2026-12-28、`docs/crates/banto-collect-save-queue-design.md`）
//!
//! `banto-collect` は読んだ行を自分の列に入れ、1 本の保存の処理がここへ渡す。書き出しの
//! 作り（バッファ・しきい値・切り替え・持ち越し・上書き）は変えず、次の口だけを足している:
//!
//! - [`TsWriter::append_queued`] — 行き先の日付（列に入れた時点の時計の日付）を渡して足す。
//!   切り替えも #424 の判定も、書く時点の時計でなくその日付で行う。行をバッファへ移し終えた
//!   所で `on_buffered` を呼ぶので、呼び手はそこで列から除ける（どの時点でも、列か書き手の
//!   どちらかがその行を持つ）。
//! - [`TsWriter::save_status`]・[`TsWriter::save_status_handle`] — 確定していない行の数と、
//!   最も古い行を列に入れた時刻。**書き手のロックを取らない**ので、書き出しが止まっている
//!   間も読める（ロックの外の写しを、書き出しを始める前と終えた後に更新する）。
//! - [`TsWriter::with_held_dates`] — 書き手の外（列）で持っている日付を写す口。保持の削除・
//!   予行・[`TsWriter::pinned_dates`] が、書き手自身の日付と同じに扱う。
//!
//! ## Wall-clock-wins upsert on a `ptime` collision (owner decision 2026-08-08)
//!
//! `Inner::flush_locked`'s `INSERT INTO samples_<n> ... VALUES ...` carries an
//! `ON CONFLICT(ptime) DO UPDATE SET c1 = excluded.c1, ...` - an upsert, not a
//! plain `INSERT` that lets `ptime INTEGER PRIMARY KEY` reject a repeat key.
//! A backward wall-clock jump (NTP sync, manual correction) makes a later
//! `append`'s `ptime_ms` land on a `ptime` this file already has a row for;
//! the owner decision (docs/improvement-plan.md H4, 2026-08-08) is "時刻合わせ
//! を行うのは今から正しい時間で実行するという意味なので、過去データより時刻
//! 合わせ後のデータを尊重する" - the wall clock is always trusted, so the
//! *newest* write for a given `ptime` always wins, overwriting whatever was
//! stored there before. This crate deliberately does not clamp `ptime_ms` to
//! be monotonic anywhere - [`TsWriter::append`] stores exactly the `ptime_ms`
//! its caller passes, every time (or rejects the row outright, never alters
//! it - see "The ptime/file-date contract" below). One consequence worth
//! spelling out: for the stretch of time the clock had jumped back over, the
//! regressed interval's old rows are only overwritten one `ptime` at a time
//! as the corrected clock ticks back up through them - a reader querying
//! mid-recovery sees a mix of old and already-overwritten samples, not an
//! atomic cutover.
//!
//! `ON CONFLICT ... DO UPDATE` rather than `INSERT OR REPLACE`: `OR REPLACE`
//! is a delete-then-insert under the hood, which would needlessly perturb the
//! rowid-is-`ptime` clustering `schema.rs`'s doc comment relies on (and
//! rewrite unrelated column bytes as ordinary `INSERT` in the (usual)
//! non-colliding case); `DO UPDATE` only touches a row that actually
//! conflicts and is a plain insert otherwise.
//!
//! The buffered form issues one multi-row `INSERT ... VALUES (...), (...),
//! ...` per group per flush (see `flush_locked` below), so a frozen or
//! backward-jumping clock that produces more than one tick at the same
//! `ptime_ms` *before the next flush* puts more than one row for that `ptime`
//! in the very same `VALUES` list. SQLite still resolves this correctly:
//! a multi-row `VALUES` upsert is applied row-at-a-time against the table
//! state built up so far *within the same statement*, so a later row that
//! collides with an earlier row of that same `INSERT` still runs the `DO
//! UPDATE` against it - last value in the batch wins, exactly as if each row
//! had been `append`ed and flushed one at a time. Pinned by
//! `tests::same_ptime_within_one_flush_batch_last_value_wins` (and
//! `tests::appending_the_same_ptime_twice_overwrites_the_stored_row` for the
//! across-flush case).
//!
//! ## The ptime/file-date contract (#424, owner decision 2026-09-24)
//!
//! The file a row goes into is picked by the clock (rotation above; for
//! [`TsWriter::append_queued`], the clock when the row was queued), not by
//! the row's own `ptime_ms`, while the read side (`banto-tsquery`'s
//! `candidate_files`) picks the files to open by the date in their *name*
//! alone. The two only agree if a row's time is near its file's date, so
//! [`TsWriter::append`] enforces that: a row is accepted only if
//! [`crate::findable::ptime_is_findable_in`]`(current file's date,
//! ptime_ms)` - the very predicate the read side's file selection is defined
//! by ([`crate::findable::candidate_date_range`]) - holds, i.e. roughly "the
//! row's time is within 24h of the file's date" (exact closed form in
//! [`crate::findable`]'s doc). Otherwise `append` returns
//! [`TstoreError::PtimeOutsideFileDate`], after `rotate_if_needed` (so the
//! check is against the file the row would really land in) and before
//! buffering: the rejected row is never added to the buffer or written. The
//! ordinary rotation that runs *before* the check still happens, though - if
//! the local date has changed since the last `append`, the rows already
//! buffered are flushed to the outgoing day's file and the writer switches to
//! the new day's file, and only then is the row rejected (pinned by
//! `tests::a_rejected_append_after_a_date_change_still_rotates_first`).
//! Without a date change, a rejection leaves the open file and the other
//! buffered rows as they were. Retention (`crate::files::prune_files`) also
//! relies on this contract, since it too goes by the file-name date alone.
//!
//! Relation to the wall-clock-wins upsert above: that decision says the
//! *value* stored for a `ptime` is always the newest `append`'s, and `ptime`
//! is never clamped or rewritten; this contract does not change that - it
//! only refuses rows that a query covering their `ptime` could miss (a
//! narrow range that does not also reach the file's date would not open
//! the file). An ordinary backward clock jump (NTP, manual correction) keeps
//! `ptime` and the rotation clock together (both come from the same clock),
//! so it is still accepted and upserted as before. What gets rejected is a
//! row whose `ptime` was taken more than about a day away from the clock
//! reading that dated the file - in collection that takes a clock jump (in
//! either direction) of at least `24h - |UTC offset|` between reading
//! `ptime` and calling `append`, which is the only way the two can drift that
//! far apart. The owner decision is to drop that one sample (the collector
//! records it through its existing append-failure path) rather than design a
//! per-file min/max `ptime` index (案 B, deferred until PLC-side timestamps
//! or back-filling historical data are needed).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use sqlx::{QueryBuilder, Sqlite, SqlitePool};
use tokio::sync::Mutex;

use crate::clock::Clock;
use crate::config::{compute_config_hash, StoreConfig};
use crate::date::LocalDate;
use crate::error::TstoreError;
use crate::files::{DataFileInfo, PruneReport};
use crate::findable::ptime_is_findable_in;
use crate::place::{DataPlace, WritableFile};
use crate::schema::{self, column_name_for_index, table_name_for_index};

/// Buffering thresholds - "既定: 1秒 or 500行" (design). Not part of
/// [`TsWriter::open`]'s signature (kept matching the design's exact
/// skeleton) - use [`TsWriter::open_with_options`] to override.
#[derive(Debug, Clone, Copy)]
pub struct WriterOptions {
    pub max_buffered_rows: usize,
    pub flush_interval_ms: i64,
}

impl Default for WriterOptions {
    fn default() -> Self {
        Self {
            max_buffered_rows: 500,
            flush_interval_ms: 1_000,
        }
    }
}

/// SQLite が 1 文に許すバインド変数の上限（`SQLITE_MAX_VARIABLE_NUMBER` の
/// 既定、3.32 以降は 32766）。複数行 INSERT は 1 行あたり `列数 + 1`
/// （`ptime` の分）個のバインドを使うので、列が多いグループは少ない行数で
/// この上限を超える（#538）。超えると `too many SQL variables` で 1 文ごと
/// 失敗する。
const MAX_SQL_BINDS_PER_STATEMENT: usize = 32_766;

/// 書き込みに失敗している間、バッファに溜め続けてよい量の既定の上限
/// （値のセル数 = 行ごとの `列数 + 1` の合計）。flush の失敗で行を戻し続ける
/// とメモリが際限なく増えるので、超えたら古い行から捨てる
/// （[`TsWriter::dropped_rows`] で件数を読める）。1 セルは `Option<f64>` で
/// 16 バイトなので、既定の 8,000,000 セルはおよそ 128MB。
/// 通常運転（500 行 / 1 秒で flush）ではまず届かない大きさ。
const DEFAULT_MAX_RETAINED_CELLS: usize = 8_000_000;

/// 1 回の複数行 INSERT に入れてよい行数。`列数 + 1` 個のバインドを使う行を
/// [`MAX_SQL_BINDS_PER_STATEMENT`] 以内に収める（最低 1 行）。
fn rows_per_statement(column_count: usize) -> usize {
    (MAX_SQL_BINDS_PER_STATEMENT / (column_count + 1)).max(1)
}

/// Compact per-group info `Inner` needs on every `append`/`flush` - derived
/// once from `StoreConfig` at `open()` time (positionally, via
/// `table_name_for_index`/`column_name_for_index`), not re-read from the
/// database: a freshly-created file's schema and this are guaranteed to
/// agree because both come from the exact same naming functions over the
/// exact same `StoreConfig`, and a *reused* file only ever gets reused when
/// its `config_hash` already matched this `StoreConfig` (`resolve_file`).
struct GroupRuntime {
    table_name: String,
    column_count: usize,
}

struct BufferedRow {
    ptime_ms: i64,
    values: Vec<Option<f64>>,
    /// 列に入れた時刻（[`WriterSaveStatus::oldest_queued_at`] のため）。
    queued_at: Instant,
}

/// [`TsWriter::append_queued`] に渡す 1 行。
#[derive(Debug, Clone, Copy)]
pub struct QueuedRow<'a> {
    pub group_key: &'a str,
    pub ptime_ms: i64,
    /// [`TsWriter::append`] の `values` と同じ。
    pub values: &'a [Option<f64>],
    /// 行き先のファイルの日付（列に入れた時点の時計のローカル日付）。
    pub file_date: LocalDate,
    /// 列に入れた時刻（単調時計）。
    pub queued_at: Instant,
}

/// 書き手の外で持っている（まだ `append_queued` していない）行の日付を写す口。書き手の
/// ロックの中から同期に呼ばれるので、短く返し、**書き手のロックを取ってはいけない**。
pub type HeldDates = Arc<dyn Fn() -> Vec<LocalDate> + Send + Sync>;

/// 書き手の中で、まだファイルに確定していない行（[`TsWriter::save_status`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriterSaveStatus {
    /// 確定していない行の数。書き出しの途中の行と、失敗して持ち越している行を含む。
    pub unsaved_rows: usize,
    /// その中で最も古い行を列に入れた時刻（単調時計）。行が無ければ `None`。
    pub oldest_queued_at: Option<Instant>,
    /// 捨てた行の累計（[`TsWriter::dropped_rows`]）。
    pub dropped_rows: u64,
}

/// ロックの外の写し。持つのは写す間だけなので、書き出しの間も待たずに読める。
#[derive(Default)]
struct Published {
    unsaved_rows: usize,
    oldest_queued_at: Option<Instant>,
    /// 開いているファイルの日付と、未書き込みの行がある日付。
    dates: Vec<LocalDate>,
}

/// 書き手を握らずに [`WriterSaveStatus`] を読む口。書き手を閉じた後も最後の値を返す。
#[derive(Clone)]
pub struct WriterStatusHandle {
    published: Arc<std::sync::Mutex<Published>>,
    dropped_rows: Arc<AtomicU64>,
}

impl std::fmt::Debug for WriterStatusHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WriterStatusHandle")
            .field(&self.status())
            .finish()
    }
}

impl WriterStatusHandle {
    fn published(&self) -> std::sync::MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn status(&self) -> WriterSaveStatus {
        let published = self.published();
        WriterSaveStatus {
            unsaved_rows: published.unsaved_rows,
            oldest_queued_at: published.oldest_queued_at,
            dropped_rows: self.dropped_rows.load(Ordering::Relaxed),
        }
    }

    /// 書き手が開いている日付と、未書き込みの行がある日付の写し。[`TsWriter::pinned_dates`]
    /// と違って書き手のロックを待たず、外で持っている日付は含まない。
    pub fn dates(&self) -> Vec<LocalDate> {
        self.published().dates.clone()
    }
}

/// 1 つの日付ぶんの未書き込みの行（グループごと、追加した順）。
type DateBuffer = HashMap<String, Vec<BufferedRow>>;

struct Inner {
    /// 置き場（#623 PR4。`crate::place` の doc）。
    place: DataPlace,
    config: StoreConfig,
    config_hash: String,
    clock: Arc<dyn Clock>,
    options: WriterOptions,
    pool: SqlitePool,
    /// `pool` のファイルの握り（[`DataPlace::Managed`] のときだけ）。`pool` を閉じ終えた後に
    /// 離す（日付の切り替え・`close`）。`close` せずに drop したときも `pool` の後に落ちるよう、
    /// `pool` より後に置く（フィールドは宣言の順に drop される）。
    pin: Option<banto_safe_root::sqlite::PinnedSqlite>,
    /// 今開いている（`pool` が指す）ファイルの日付。
    current_date: LocalDate,
    #[allow(dead_code)] // kept for diagnostics/future use; not read today
    current_seq: u32,
    groups: HashMap<String, GroupRuntime>,
    /// 未書き込みの行を、行き先のファイルの日付ごとに持つ（#542）。ふだんは
    /// `current_date` の 1 つだけ。日付の切り替えの flush が失敗している間は、
    /// 新しい日付の行をここに別に溜める（「Rotation」の失敗時の説明を参照）。
    buffers: BTreeMap<LocalDate, DateBuffer>,
    /// 全日付を通した行数。
    buffered_row_count: usize,
    /// 全日付を通した値のセル数（行ごとに `values.len() + 1`）。
    /// `max_retained_cells` と比べる。
    buffered_cells: usize,
    max_retained_cells: usize,
    /// 上限超過で捨てた行と、close の最後の flush が失敗して書けなかった行の
    /// 累計。`TsWriter::dropped_rows` が読む。
    dropped_rows: Arc<AtomicU64>,
    /// 今の失敗の連続（flush が成功するまで）の間に、捨てたことをすでに
    /// ログへ出したか。1 行ごとに出すと失敗が続く間ログが溢れる。
    drop_logged: bool,
    last_flush_ms: i64,
    /// 未書き込みの行の中で最も古い `queued_at`。
    oldest_queued_at: Option<Instant>,
    /// ロックの外の写し（[`Inner::publish`] が更新する）。
    status: WriterStatusHandle,
    /// [`TsWriter::with_held_dates`]。
    held_dates: Option<HeldDates>,
}

/// One data-file series' writer. Cheap to hold across a long-running
/// process (I3b's collection engine keeps exactly one of these per
/// `StoreConfig` snapshot) - all mutable state lives behind one internal
/// `tokio::sync::Mutex`, so every public method takes `&self` and can be
/// called concurrently from multiple collection-group poll loops without
/// external synchronization; the mutex simply serializes them, which is
/// also what makes "batch everything pending into one transaction" work.
pub struct TsWriter {
    inner: Mutex<Inner>,
    /// `Inner::dropped_rows` と同じカウンタ。ロックを取らずに読めるように
    /// 外に持つ。
    dropped_rows: Arc<AtomicU64>,
    /// `Inner::status` と同じ写し。
    status: WriterStatusHandle,
}

// Manual `Debug` (not `#[derive]`): `Inner` holds `Arc<dyn Clock>`, and
// `Clock` does not require `Debug` (it is a minimal, `dyn`-compatible
// trait - see `clock.rs`'s doc comment - adding a `Debug` supertrait bound
// there purely to satisfy a derive here would leak an unrelated requirement
// onto every future `Clock` implementor). Tests only need this for
// `Result::unwrap_err`'s `T: Debug` bound, not real inspection, so a
// constant placeholder is enough.
impl std::fmt::Debug for TsWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsWriter").finish_non_exhaustive()
    }
}

impl TsWriter {
    /// Open (or create) today's data file for `config` under `data_dir`,
    /// with default [`WriterOptions`]. See [`Self::open_with_options`] for
    /// custom buffering thresholds.
    pub async fn open(
        data_dir: &Path,
        config: StoreConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, TstoreError> {
        Self::open_with_options(data_dir, config, clock, WriterOptions::default()).await
    }

    pub async fn open_with_options(
        data_dir: &Path,
        config: StoreConfig,
        clock: Arc<dyn Clock>,
        options: WriterOptions,
    ) -> Result<Self, TstoreError> {
        Self::open_in(
            DataPlace::Path(data_dir.to_path_buf()),
            config,
            clock,
            options,
        )
        .await
    }

    /// [`Self::open_with_options`] の置き場を [`DataPlace`] で受ける版（#623 PR4）。
    /// [`DataPlace::Managed`] なら、日付ファイルの列挙・開く・保持期間の削除を握ったフォルダ
    /// 基準で行い、開いているファイルの本体・`-wal`・`-shm` を握り続ける（`crate::place` の
    /// doc）。[`DataPlace::Path`] は `open_with_options` と同じ。
    pub async fn open_in(
        place: DataPlace,
        config: StoreConfig,
        clock: Arc<dyn Clock>,
        options: WriterOptions,
    ) -> Result<Self, TstoreError> {
        config.validate()?;
        place.prepare()?;

        let config_hash = compute_config_hash(&config);
        let now_ms = clock.now_ms();
        let today = LocalDate::from_epoch_ms(now_ms, clock.utc_offset_ms());
        let (file, seq) = resolve_file(&place, &config, &config_hash, today, now_ms).await?;
        let groups = build_group_runtime(&config);
        let dropped_rows = Arc::new(AtomicU64::new(0));
        let status = WriterStatusHandle {
            published: Arc::new(std::sync::Mutex::new(Published {
                dates: vec![today],
                ..Published::default()
            })),
            dropped_rows: dropped_rows.clone(),
        };

        Ok(Self {
            dropped_rows: dropped_rows.clone(),
            status: status.clone(),
            inner: Mutex::new(Inner {
                place,
                config,
                config_hash,
                clock,
                options,
                pool: file.pool,
                pin: file.pin,
                current_date: today,
                current_seq: seq,
                groups,
                buffers: BTreeMap::new(),
                buffered_row_count: 0,
                buffered_cells: 0,
                max_retained_cells: DEFAULT_MAX_RETAINED_CELLS,
                dropped_rows,
                drop_logged: false,
                last_flush_ms: now_ms,
                oldest_queued_at: None,
                status,
                held_dates: None,
            }),
        })
    }

    /// 書き手の外（列）で持っている日付を写す口を付ける。以後、保持の削除・予行・
    /// [`Self::pinned_dates`] は、その日付も書き手自身の日付と同じに扱う（消さない・締めない）。
    /// 最初の行を列に入れる前に付けること。
    pub fn with_held_dates(mut self, held_dates: HeldDates) -> Self {
        self.inner.get_mut().held_dates = Some(held_dates);
        self
    }

    /// Buffer one group's one-period sample. `values` must be exactly
    /// `group_key`'s configured tag count, in `GroupConfig.tags` order;
    /// `None` = missing sample (NULL). May trigger an in-line rotation
    /// (local-midnight crossed) and/or flush (thresholds crossed) - see this
    /// module's doc comment.
    ///
    /// Rejects a `ptime_ms` that a query covering it could miss in the
    /// (post-rotation) current file with
    /// [`TstoreError::PtimeOutsideFileDate`]; see "The ptime/file-date
    /// contract" in this module's doc. A rejected
    /// row is never added to the buffer. The normal date rotation that runs
    /// before the check (flushing the rows already buffered and switching
    /// files) can still have happened by the time the error is returned.
    ///
    /// `Err` は「この行を受け付けなかった」とは限らない（#538 / #542）。
    /// 検証のエラー（未知のグループ・値の数・上の #424 の拒否）では行は
    /// 溜めないが、**書き込みの失敗**（しきい値で走った flush や、日付の
    /// 切り替えの flush の失敗）では、行はバッファに溜めたうえで、その失敗を
    /// 返す。溜めた行は次に書けたときに書かれ、失ったぶんは
    /// [`Self::dropped_rows`] にだけ数える。
    pub async fn append(
        &self,
        group_key: &str,
        ptime_ms: i64,
        values: &[Option<f64>],
    ) -> Result<(), TstoreError> {
        let mut inner = self.inner.lock().await;
        // この行の行き先の日付。時計を読むのは 1 回だけにして、切り替えの
        // 判定・#424 の判定・溜める先を同じ日付にそろえる。
        let today = LocalDate::from_epoch_ms(inner.clock.now_ms(), inner.clock.utc_offset_ms());
        let row = QueuedRow {
            group_key,
            ptime_ms,
            values,
            file_date: today,
            queued_at: Instant::now(),
        };
        inner.append_row(row, || {}).await
    }

    /// [`Self::append`] の、行き先の日付と列に入れた時刻を渡す版（このモジュールの doc
    /// 「列を挟む書き手」）。書く時点の時計は、日付の切り替えにも #424 の判定にも使わない。
    ///
    /// `on_buffered` は、行をバッファへ移し終えた所で**書き手のロックの中から**同期に 1 回だけ
    /// 呼ぶ。その後に書き出し（ディスクの待ち）が続くので、呼び手はここで列から行を除ける。
    /// 検証のエラーで行を受け付けなかったときは呼ばない。`Err` の意味は [`Self::append`] と
    /// 同じで、書き込みの失敗では `on_buffered` を呼んだ後に `Err` を返す。
    pub async fn append_queued(
        &self,
        row: QueuedRow<'_>,
        on_buffered: impl FnOnce() + Send,
    ) -> Result<(), TstoreError> {
        self.inner.lock().await.append_row(row, on_buffered).await
    }

    /// Force a flush of whatever is currently buffered, regardless of
    /// thresholds. A no-op (not an error) if nothing is buffered.
    ///
    /// 日付の切り替えの失敗で別の日付宛ての行が残っていれば、その日付の
    /// ファイルへの切り替えも行う（#542）。残っていなければ、日付が変わって
    /// いても切り替えはしない（従来どおり、切り替えは次の `append` で行う）。
    pub async fn flush(&self) -> Result<(), TstoreError> {
        let mut inner = self.inner.lock().await;
        inner.flush_all().await
    }

    /// 書き込みの失敗が続いてバッファの上限を超え、古い順に捨てた行の累計。
    /// 0 でなければデータに欠けがある（flush の失敗で残した行が溜まり
    /// すぎた。#538）。アプリはこれを見て利用者に知らせられる。
    /// 日付の切り替えの失敗中に溜めた新しい日付の行も同じ上限に含む（#542）。
    pub fn dropped_rows(&self) -> u64 {
        self.dropped_rows.load(Ordering::Relaxed)
    }

    /// まだ確定していない行の数と、最も古い行を列に入れた時刻。書き手のロックを取らない
    /// （このモジュールの doc「列を挟む書き手」）。
    pub fn save_status(&self) -> WriterSaveStatus {
        self.status.status()
    }

    /// [`Self::save_status`] を、書き手を握らずに読む口。
    pub fn save_status_handle(&self) -> WriterStatusHandle {
        self.status.clone()
    }

    /// 保持期間を過ぎたデータファイルを消す（#538）。[`crate::files::prune_files`]
    /// と同じ判定だが、**このライターが今開いている日付と、未書き込みの行を
    /// 持っている日付のファイルは、古くても消さない**。flush が失敗して日付の
    /// 切り替え（rotation）ができないと、ライターは古い日付のファイルを
    /// 開いたまま、その日付宛ての未書き込みの行を持ち続ける（#542 以降は、
    /// 新しい日付宛ての行も別に持つ）。外から `prune_files` を呼ぶと、その
    /// ファイルを（保持日数が小さいと）消してしまい、書き込みの回復後に行の
    /// 行き先が無くなる。ここでは**ライターのロックを持ったまま**判定と削除を
    /// するので、判定のあとにライターが別の日付へ切り替わる競合も起きない。
    /// 切り替えが成功して古い日付のファイルを閉じ、その日付の行を書き終えた
    /// あとの掃除では、通常どおり消せる。削除は同期の `std::fs`（握ったフォルダの
    /// 置き場では `ManagedDir::remove` で、付随の `-wal`・`-shm` も消す。
    /// [`DataPlace::prune_files`]、#623 PR4）で、ロックを持つ時間はファイル数に
    /// 比例する短さ。
    pub async fn prune_files(
        &self,
        retention_days: u32,
        today: LocalDate,
    ) -> Result<PruneReport, TstoreError> {
        self.prune_files_until(retention_days, today, &|| false)
            .await
    }

    /// [`Self::prune_files`] の、日付ファイルの間で止められる版
    /// （[`DataPlace::prune_files_until`]）。`stop` は書き手のロックの下で同期に呼ぶ。
    pub async fn prune_files_until(
        &self,
        retention_days: u32,
        today: LocalDate,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<PruneReport, TstoreError> {
        let inner = self.inner.lock().await;
        inner
            .place
            .prune_files_until(retention_days, today, &inner.pinned_dates(), stop)
    }

    /// Run an alternative directory-backed prune while holding the same
    /// writer lock and protecting both the current file and buffered dates.
    /// The callback is synchronous so no rotation can interleave with it.
    pub async fn prune_files_with(
        &self,
        retention_days: u32,
        today: LocalDate,
        prune: impl FnOnce(u32, LocalDate, &[LocalDate]) -> Result<PruneReport, TstoreError>,
    ) -> Result<PruneReport, TstoreError> {
        let inner = self.inner.lock().await;
        prune(retention_days, today, &inner.pinned_dates())
    }

    /// [`Self::prune_files`] の、消す候補 1 つずつに `may_delete` を呼び、真のものだけを消す版
    /// （#1306 段 3 の ②。[`DataPlace::prune_files_checked`]）。**書き手のロックを持ったまま**
    /// 候補の判定と削除を続けて行うので、判定と削除の間に書き手が日付を切り替えて候補へ
    /// 書くことは無い。書き手が開いている日付・未書き込みの行がある日付は候補にならない。
    ///
    /// `may_delete` の間もロックを持ち、その間の `append` は待たされる。重い確かめ（大きな
    /// ファイルのハッシュなど）はロックの外で先に済ませ、ここでは軽い読み直しだけにすること。
    pub async fn prune_files_checked<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        may_delete: F,
    ) -> Result<PruneReport, TstoreError>
    where
        F: FnMut(DataFileInfo) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        self.prune_files_checked_as(
            retention_days,
            today,
            &crate::PruneAction::Delete,
            may_delete,
        )
        .await
    }

    /// [`Self::prune_files_checked`] の、真になった候補を `action` で片付ける版（#1306 ⑤b。
    /// [`crate::PruneAction::Evacuate`] なら消す代わりに退避のフォルダへ移す。
    /// [`DataPlace::prune_files_checked_as`]）。同じく書き手のロックを持ったまま行う。
    pub async fn prune_files_checked_as<F, Fut>(
        &self,
        retention_days: u32,
        today: LocalDate,
        action: &crate::PruneAction,
        may_delete: F,
    ) -> Result<PruneReport, TstoreError>
    where
        F: FnMut(DataFileInfo) -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let inner = self.inner.lock().await;
        let pinned = inner.pinned_dates();
        inner
            .place
            .prune_files_checked_as(retention_days, today, &pinned, action, may_delete)
            .await
    }

    /// [`Self::prune_files`] の予行（何も消さない）。同じロックの下で、同じ
    /// 「開いている日付と未書き込みの行がある日付は消さない」判定をするので、
    /// 設定画面の削除予定数と実際に消える数がずれない（#541）。
    pub async fn plan_prune(
        &self,
        retention_days: u32,
        today: LocalDate,
    ) -> Result<PruneReport, TstoreError> {
        let inner = self.inner.lock().await;
        inner
            .place
            .plan_prune(retention_days, today, &inner.pinned_dates())
    }

    /// 書き手が今開いている日付、未書き込みの行がある日付、書き手の外で持っている日付
    /// （[`Self::with_held_dates`]。[`Self::prune_files`] が消さない日付と同じ）を、書き手のロックの下で
    /// 読んだ写し（#1306 段 3: 2 段目の書き出しはこれらの日付を締めない）。
    ///
    /// ロックを離した後は古くなりうる（時計が戻って書き手がその日付へ戻るなど）。呼ぶ側は
    /// これを「今は締めない」の目安にだけ使い、正しさは元の版（`data_version`）の見直しで
    /// 守ること（書き出しの後に書かれたら、次の見直しで版が合わず作り直す）。
    pub async fn pinned_dates(&self) -> Vec<LocalDate> {
        self.inner.lock().await.pinned_dates()
    }

    /// 失敗中に溜めてよい量の上限（値のセル数）を変える。主にテスト用。
    /// 既定は 8,000,000 セル。0 は 1 に切り上げる。
    pub async fn set_max_retained_cells(&self, cells: usize) {
        let mut inner = self.inner.lock().await;
        inner.max_retained_cells = cells.max(1);
        inner.enforce_retention_cap();
        inner.publish();
    }

    /// Flush any remaining buffered rows and close the underlying
    /// connection pool. Consumes `self` - there is no further use for a
    /// `TsWriter` after `close()` (mirrors `sqlx::SqlitePool::close`'s
    /// "graceful shutdown" contract).
    ///
    /// 最後の flush（日付の切り替えの失敗で残った別の日付の行を含む、#542）が
    /// 失敗したときは、書けなかった行の数を [`Self::dropped_rows`] のカウンタに
    /// 足してログへ出し、接続を閉じてからそのエラーを返す。`self` を消費する
    /// ので、呼び出し側が件数を知る手段はログになる。
    pub async fn close(self) -> Result<(), TstoreError> {
        let mut inner = self.inner.into_inner();
        let result = inner.flush_all().await;
        if let Err(err) = &result {
            let lost = inner.buffered_row_count as u64;
            if lost > 0 {
                inner.dropped_rows.fetch_add(lost, Ordering::Relaxed);
                eprintln!(
                    "banto-tstore: 終了時の書き込みに失敗したため、未書き込みの {lost} 行を捨てました（失敗の間に捨てた行は累計 {} 行）: {err}",
                    inner.dropped_rows.load(Ordering::Relaxed)
                );
                inner.buffers.clear();
                inner.buffered_row_count = 0;
                inner.buffered_cells = 0;
                inner.oldest_queued_at = None;
                inner.publish();
            }
        }
        // 握りは pool を閉じ終えた後に離す（#623 PR4）。
        WritableFile {
            pool: inner.pool,
            pin: inner.pin,
        }
        .close()
        .await;
        result
    }
}

impl Inner {
    /// [`TsWriter::append`]・[`TsWriter::append_queued`] の中身。
    async fn append_row(
        &mut self,
        row: QueuedRow<'_>,
        on_buffered: impl FnOnce() + Send,
    ) -> Result<(), TstoreError> {
        let QueuedRow {
            group_key,
            ptime_ms,
            values,
            file_date,
            queued_at,
        } = row;
        // 切り替えが失敗しても、ここではまだ返さない（#542）。行は `file_date`
        // 宛てに溜めてから、最後にこの失敗を返す。
        let rotation = self.rotate_if_needed(Some(file_date)).await;

        let expected = self
            .groups
            .get(group_key)
            .ok_or_else(|| TstoreError::UnknownGroup(group_key.to_string()))?
            .column_count;
        if values.len() != expected {
            return Err(TstoreError::ValueCountMismatch {
                group_key: group_key.to_string(),
                expected,
                actual: values.len(),
            });
        }
        // #424 contract (this module's doc, "The ptime/file-date contract"):
        // checked against the file this row would actually land in - i.e.
        // *after* `rotate_if_needed` - and before anything is buffered, so a
        // rejected row is never written. Any rotation `rotate_if_needed` just
        // did (flush of the old day's buffer, file switch) stands.
        // 切り替えが失敗していても、行き先は `file_date` のファイル（回復後に
        // 切り替えてから書く）なので、判定も `file_date` に対して行う。
        if !ptime_is_findable_in(file_date, ptime_ms) {
            return Err(TstoreError::PtimeOutsideFileDate {
                ptime_ms,
                file_date,
            });
        }

        self.buffers
            .entry(file_date)
            .or_default()
            .entry(group_key.to_string())
            .or_default()
            .push(BufferedRow {
                ptime_ms,
                values: values.to_vec(),
                queued_at,
            });
        self.buffered_row_count += 1;
        self.buffered_cells += values.len() + 1;
        self.oldest_queued_at = Some(match self.oldest_queued_at {
            Some(oldest) => oldest.min(queued_at),
            None => queued_at,
        });
        self.enforce_retention_cap();
        // 書き出しで止まる前に写しへ出す。`on_buffered` で列から除くのはその後なので、
        // 列 → 写しの順に見る読み手から行が消えて見えることは無い。
        self.publish();
        on_buffered();

        // 切り替えが済んでいないなら、しきい値の flush はしない（開いている
        // ファイルの日付の行はもう書けないと分かっている）。次の append が
        // 切り替えからやり直す。
        rotation?;
        self.maybe_flush().await
    }

    /// ロックの外の写し（[`WriterStatusHandle`]）を今の状態に合わせる。
    fn publish(&self) {
        let mut published = self.status.published();
        published.unsaved_rows = self.buffered_row_count;
        published.oldest_queued_at = self.oldest_queued_at;
        published.dates.clear();
        published.dates.extend(self.own_dates());
    }

    /// 残っている行から `oldest_queued_at` を求め直す（行が減ったとき）。
    fn refresh_oldest(&mut self) {
        self.oldest_queued_at = self
            .buffers
            .values()
            .flat_map(|groups| groups.values())
            .flatten()
            .map(|row| row.queued_at)
            .min();
    }

    async fn maybe_flush(&mut self) -> Result<(), TstoreError> {
        let now_ms = self.clock.now_ms();
        let should_flush = self.buffered_row_count >= self.options.max_buffered_rows
            || now_ms - self.last_flush_ms >= self.options.flush_interval_ms;
        if should_flush {
            self.flush_all().await
        } else {
            Ok(())
        }
    }

    /// 開いているファイルの日付と、未書き込みの行がある日付（重ならない）。
    fn own_dates(&self) -> impl Iterator<Item = LocalDate> + '_ {
        self.buffers
            .keys()
            .copied()
            .chain((!self.buffers.contains_key(&self.current_date)).then_some(self.current_date))
    }

    /// 消してはいけない日付: 開いているファイルの日付、未書き込みの行がある日付
    /// （#538 / #542）、書き手の外で持っている日付（[`TsWriter::with_held_dates`]）。
    fn pinned_dates(&self) -> Vec<LocalDate> {
        let mut dates: Vec<LocalDate> = self.own_dates().collect();
        if let Some(held) = &self.held_dates {
            for date in held() {
                if !dates.contains(&date) {
                    dates.push(date);
                }
            }
        }
        dates
    }

    /// 溜めた行を全部書く。別の日付宛ての行が残っていれば、その日付の
    /// ファイルへ切り替えながら書き、最後に開いているファイルの行を書く。
    async fn flush_all(&mut self) -> Result<(), TstoreError> {
        self.rotate_if_needed(None).await?;
        self.flush_locked().await
    }

    /// Check for a local-midnight crossing and, if one occurred since the
    /// currently-open file was resolved, flush the outgoing day's buffer
    /// into its (still-open) file, then resolve/open today's file.
    ///
    /// #542: 開いているファイル以外の日付宛ての行（切り替えの flush が失敗
    /// していた間に溜めたもの）が残っていれば、`target` より先にそれらを
    /// 日付の順に片付ける: 開いているファイルの行を書く → 次の日付の
    /// ファイルを開く、を繰り返す。1 歩ごとに日付が 1 つ片付くので必ず
    /// 終わる。途中で失敗したら、その時点の状態（書けた日付は書けたまま、
    /// 残りはバッファに）で `Err` を返し、次の呼び出しが続きからやり直す。
    /// `target` が `None` なら、残った日付を片付けるだけで、時計の日付へは
    /// 切り替えない（`flush`/`close` 用）。
    async fn rotate_if_needed(&mut self, target: Option<LocalDate>) -> Result<(), TstoreError> {
        loop {
            let next = self
                .buffers
                .keys()
                .copied()
                .find(|date| *date != self.current_date)
                .or(target.filter(|date| *date != self.current_date));
            let Some(next) = next else {
                return Ok(());
            };

            self.flush_locked().await?;
            let now_ms = self.clock.now_ms();
            let (file, seq) =
                resolve_file(&self.place, &self.config, &self.config_hash, next, now_ms).await?;
            let old = WritableFile {
                pool: std::mem::replace(&mut self.pool, file.pool),
                pin: std::mem::replace(&mut self.pin, file.pin),
            };
            // `pool` と同時に替える（閉じる途中で処理が落ちても、違う日付のファイルへ
            // 書かないため）。
            self.current_date = next;
            self.current_seq = seq;
            // 前の日付の握りは、その pool を閉じ終えた後に離す（#623 PR4）。
            old.close().await;
            self.publish();
        }
    }

    /// 開いているファイルの日付宛てに溜めた行を書く。**失敗してもバッファは
    /// 減らさない**（#538）: 以前は `buffer.drain()` で先に取り出していたので、
    /// 書き込みが失敗するとその回の全グループの行が戻らなかった。今は書く間
    /// バッファを借りるだけで、トランザクションがコミットできた後にだけ
    /// その日付のぶんを取り除く。失敗したときは行がそのまま残り（順序も
    /// 保たれる）、次の flush でもう一度書く。
    /// 1 文あたりの行数は [`rows_per_statement`] で区切る。
    async fn flush_locked(&mut self) -> Result<(), TstoreError> {
        let date = self.current_date;
        let Some(buffer) = self.buffers.get(&date) else {
            return Ok(());
        };
        if buffer.values().all(Vec::is_empty) {
            self.buffers.remove(&date);
            return Ok(());
        }

        let mut tx = self.pool.begin().await?;
        for (group_key, rows) in buffer {
            if rows.is_empty() {
                continue;
            }
            let table_name = &self
                .groups
                .get(group_key)
                .expect("buffered rows only ever exist for a group validated at append() time")
                .table_name;

            let column_count = rows[0].values.len();
            let mut column_list = String::from("ptime");
            for i in 0..column_count {
                column_list.push_str(", ");
                column_list.push_str(&column_name_for_index(i));
            }

            for chunk in rows.chunks(rows_per_statement(column_count)) {
                let mut query_builder: QueryBuilder<Sqlite> =
                    QueryBuilder::new(format!("INSERT INTO {table_name} ({column_list}) "));
                query_builder.push_values(chunk.iter(), |mut binder, row| {
                    binder.push_bind(row.ptime_ms);
                    for value in &row.values {
                        binder.push_bind(*value);
                    }
                });
                // Upsert, not a plain INSERT (owner decision 2026-08-08, see this
                // module's doc comment "Wall-clock-wins upsert on a `ptime`
                // collision"): a backward clock jump can make this batch's
                // `ptime` collide with an already-written row (or, within one
                // batch, with an earlier row of this same statement) - every
                // value column is replaced from `excluded` rather than letting
                // `ptime INTEGER PRIMARY KEY` reject the repeat, so the newest
                // write always wins. `ON CONFLICT ... DO UPDATE`, not `INSERT OR
                // REPLACE`: `OR REPLACE` is a delete+insert that would disturb
                // the rowid-is-`ptime` clustering `schema.rs`'s doc comment
                // relies on; `DO UPDATE` only touches an actually-colliding row.
                //
                // A zero-tag group (`StoreConfig::validate` allows one - see
                // `config.rs::validate_allows_a_group_with_zero_tags`) has no
                // value column to reassign, so `DO UPDATE SET` would have an
                // empty (invalid) SET list; `DO NOTHING` is the exact right
                // behaviour there anyway - with no columns beyond `ptime` itself,
                // a colliding row is byte-for-byte indistinguishable from the one
                // already stored.
                if column_count == 0 {
                    query_builder.push(" ON CONFLICT(ptime) DO NOTHING");
                } else {
                    query_builder.push(" ON CONFLICT(ptime) DO UPDATE SET ");
                    for i in 0..column_count {
                        if i > 0 {
                            query_builder.push(", ");
                        }
                        let column = column_name_for_index(i);
                        query_builder.push(format!("{column} = excluded.{column}"));
                    }
                }
                // 文を区切っても、行は元の順に同じトランザクションで流すので
                // 「同じ ptime は後の値が勝つ」は変わらない。`?` で抜けるとき
                // `tx` は drop されて巻き戻り、バッファはそのまま残る。
                query_builder.build().execute(&mut *tx).await?;
            }
        }
        // 元の版（`data_version`）は `samples_<n>` のトリガが同じトランザクションで進める。
        tx.commit().await?;

        if let Some(flushed) = self.buffers.remove(&date) {
            for rows in flushed.values() {
                self.buffered_row_count -= rows.len();
                self.buffered_cells -= rows.iter().map(|r| r.values.len() + 1).sum::<usize>();
            }
            self.refresh_oldest();
            self.publish();
        }
        // 全部の日付を書き終えたときだけ「回復した」とみなす。切り替えの途中
        // （古い日付は書けたが新しい日付が残っている）ではまだ言わない。
        if self.buffers.is_empty() && self.drop_logged {
            self.drop_logged = false;
            eprintln!(
                "banto-tstore: 書き込みが回復しました（失敗の間に捨てた行は累計 {} 行）",
                self.dropped_rows.load(Ordering::Relaxed)
            );
        }
        self.last_flush_ms = self.clock.now_ms();
        Ok(())
    }

    /// バッファが `max_retained_cells` を超えたら、全日付・全グループを通して
    /// 時刻（`ptime`）の古い行から捨てる。ここに来るほど溜まるのは flush の
    /// 失敗が続いているときだけ。捨てた行数は [`TsWriter::dropped_rows`] に
    /// 数え、失敗の連続ごとに最初の 1 回だけログへ出す。日付の切り替えの
    /// 失敗中に溜めた新しい日付の行も同じ上限に含む（#542）。
    ///
    /// 捨てる行は**一度に選ぶ**: 全行の `(ptime, 日付とグループ, 位置)` を
    /// 集めて並べ替え、古い方から必要な数だけ印を付け、日付とグループの組
    /// ごとに 1 回の `retain` で除く（O(n log n)。1 行捨てるたびに全グループを
    /// 走査するとライターのロックを持ったまま O(行数 x グループ数) になる）。
    /// 時計の巻き戻しは許されている（`ptime` が単調でない）ので、グループ内の
    /// 挿入順ではなく `ptime` で「古い」を決める。残る行の順序は変えない。
    /// 上限の 7/8 までまとめて捨てるのは、超えるたびに作業が走らないように
    /// するため。
    fn enforce_retention_cap(&mut self) {
        if self.buffered_cells <= self.max_retained_cells {
            return;
        }
        let target = self.max_retained_cells - self.max_retained_cells / 8;
        let slots: Vec<(LocalDate, &String)> = self
            .buffers
            .iter()
            .flat_map(|(date, groups)| groups.keys().map(move |key| (*date, key)))
            .collect();
        let mut candidates: Vec<(i64, usize, usize)> = Vec::with_capacity(self.buffered_row_count);
        for (s, (date, key)) in slots.iter().enumerate() {
            for (i, row) in self.buffers[date][*key].iter().enumerate() {
                candidates.push((row.ptime_ms, s, i));
            }
        }
        candidates.sort_unstable();

        let mut cells = self.buffered_cells;
        let mut rows_left = self.buffered_row_count;
        let mut doomed: Vec<HashSet<usize>> = vec![HashSet::new(); slots.len()];
        let mut dropped = 0u64;
        for (_, s, i) in candidates {
            if cells <= target || rows_left <= 1 {
                break;
            }
            let (date, key) = slots[s];
            cells -= self.buffers[&date][key][i].values.len() + 1;
            rows_left -= 1;
            dropped += 1;
            doomed[s].insert(i);
        }
        let doomed: Vec<(LocalDate, String, HashSet<usize>)> = slots
            .into_iter()
            .zip(doomed)
            .filter(|(_, set)| !set.is_empty())
            .map(|((date, key), set)| (date, key.clone(), set))
            .collect();
        for (date, key, set) in doomed {
            let Some(groups) = self.buffers.get_mut(&date) else {
                continue;
            };
            if let Some(rows) = groups.get_mut(&key) {
                let mut index = 0usize;
                rows.retain(|_| {
                    let keep = !set.contains(&index);
                    index += 1;
                    keep
                });
                if rows.is_empty() {
                    groups.remove(&key);
                }
            }
            if groups.is_empty() {
                self.buffers.remove(&date);
            }
        }
        self.buffered_cells = cells;
        self.buffered_row_count = rows_left;
        self.refresh_oldest();
        if dropped > 0 {
            self.dropped_rows.fetch_add(dropped, Ordering::Relaxed);
            if !self.drop_logged {
                self.drop_logged = true;
                eprintln!(
                    "banto-tstore: 書き込みの失敗が続いてバッファが上限（{} セル）を超えたため、古い行から捨てています",
                    self.max_retained_cells
                );
            }
        }
    }
}

fn build_group_runtime(config: &StoreConfig) -> HashMap<String, GroupRuntime> {
    config
        .groups
        .iter()
        .enumerate()
        .map(|(index, group)| {
            (
                group.key.clone(),
                GroupRuntime {
                    table_name: table_name_for_index(index),
                    column_count: group.tags.len(),
                },
            )
        })
        .collect()
}

/// Resolve the writable file for `date`: reuse the highest-`-NNN` existing
/// file for `date` if its recorded `config_hash` matches `config_hash`,
/// otherwise create the next `-NNN` (or `-001` if none exists yet) with a
/// freshly-generated schema. Shared by [`TsWriter::open_with_options`] (initial
/// open) and [`Inner::rotate_if_needed`] (midnight rollover) - see this
/// module's doc comment on why both go through one function.
///
/// #623 PR4: ファイルは `place` で開く（[`DataPlace::Managed`] なら握ってから）。設定の
/// 不一致で付け替えるとき・スキーマを読めない/作れないときは、開いた pool を閉じ終えてから
/// 握りを離す（[`WritableFile::close`]）。
///
/// #1304: スキーマは [`schema::create_schema`] で「空なら作る」。作れなかったファイルを名前で
/// 消すことはしない（`open_writable` は既存のファイルも開き、`Managed` の握りも `close` で
/// 離れるので、消す時点で同じファイルだと言えない。使われている収集ファイルを消しうる）。
/// 表の無いファイル（前回の作成の失敗の残骸）は、次の open が同じ連番で作り直す。
async fn resolve_file(
    place: &DataPlace,
    config: &StoreConfig,
    config_hash: &str,
    date: LocalDate,
    created_at_ms: i64,
) -> Result<(WritableFile, u32), TstoreError> {
    let (file, seq) = match place.latest_file_for_date(date)? {
        Some(existing) => {
            let name = existing
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("一覧から選んだ名前は UTF-8")
                .to_string();
            let file = place.open_writable(&name).await?;
            match schema::read_file_meta(&file.pool).await {
                Ok(meta) if meta.config_hash == config_hash => return Ok((file, existing.seq)),
                Ok(_) => {
                    file.close().await;
                    let seq = existing.seq + 1;
                    (
                        place
                            .open_writable(&schema::data_file_name(date, seq))
                            .await?,
                        seq,
                    )
                }
                // #1304: `tstore_meta` が無い。表の無い残骸なら同じ連番で作り直す。別の表がある
                // ファイルは `create_schema` が何も変えずに AlreadyInitialized を返し、読み直しで
                // 今までどおり `Uninitialized` の誤りになる。
                Err(TstoreError::Uninitialized(_)) => (file, existing.seq),
                Err(err) => {
                    file.close().await;
                    return Err(err);
                }
            }
        }
        None => (
            place
                .open_writable(&schema::data_file_name(date, 1))
                .await?,
            1,
        ),
    };
    init_or_adopt(place, file, seq, config, config_hash, date, created_at_ms).await
}

/// 開いた `file`（連番 `seq`）を「空なら作る」で初期化する（#1304）。ロックを取った時点で
/// 別の初期化が済んでいたら（[`schema::SchemaInit::AlreadyInitialized`]）、メタ情報を読み直し、
/// `config_hash` が合えばそのファイルを使い、合わなければ次の連番へ進む（既存のファイルの
/// 設定が違うときの付け替えと同じ規則）。どの分かれでも、表のあるファイルには書かない。
/// 読み直しが誤り（他の表があって `tstore_meta` が無い・版が合わない）なら、その誤りを返す。
async fn init_or_adopt(
    place: &DataPlace,
    mut file: WritableFile,
    mut seq: u32,
    config: &StoreConfig,
    config_hash: &str,
    date: LocalDate,
    created_at_ms: i64,
) -> Result<(WritableFile, u32), TstoreError> {
    loop {
        match schema::create_schema(&file.pool, config, config_hash, date, created_at_ms).await {
            Ok(schema::SchemaInit::Created) => return Ok((file, seq)),
            Ok(schema::SchemaInit::AlreadyInitialized) => {
                match schema::read_file_meta(&file.pool).await {
                    Ok(meta) if meta.config_hash == config_hash => return Ok((file, seq)),
                    Ok(_) => {
                        file.close().await;
                        seq += 1;
                        file = place
                            .open_writable(&schema::data_file_name(date, seq))
                            .await?;
                    }
                    Err(err) => {
                        file.close().await;
                        return Err(err);
                    }
                }
            }
            Err(err) => {
                file.close().await;
                return Err(err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use crate::config::{GroupConfig, TagColumn};
    use crate::files::list_data_files;
    use crate::reader::TsReader;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "banto-tstore-test-writer-{}-{label}-{id}",
                std::process::id()
            ));
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        /// Retries on a short delay - see `crate::test_support`'s module doc
        /// for the full Windows WAL-close-timing rationale and why every
        /// test using `TempDir` must run on a multi-thread tokio runtime
        /// with >= 2 workers (hence every test below is annotated
        /// `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`
        /// rather than the bare `#[tokio::test]`).
        fn drop(&mut self) {
            crate::test_support::retry_remove(&self.0, |p| std::fs::remove_dir_all(p));
        }
    }

    fn tag(key: &str, unit: Option<&str>, decimals: u8) -> TagColumn {
        TagColumn {
            key: key.to_string(),
            name: format!("Tag {key}"),
            data_type: "f32".to_string(),
            unit: unit.map(str::to_string),
            decimals,
        }
    }

    fn two_group_config() -> StoreConfig {
        StoreConfig {
            groups: vec![
                GroupConfig {
                    key: "g1".to_string(),
                    name: "Group 1".to_string(),
                    period_ms: 1_000,
                    tags: vec![tag("t1", Some("degC"), 1), tag("t2", None, 0)],
                },
                GroupConfig {
                    key: "g2".to_string(),
                    name: "Group 2".to_string(),
                    period_ms: 100,
                    tags: vec![tag("t3", Some("kPa"), 2)],
                },
            ],
        }
    }

    // JST-like fixed offset used throughout - exercises offset handling
    // without depending on the host's actual local timezone.
    const OFFSET_MS: i64 = 9 * 3_600_000;

    // 2026-07-12T00:00:00Z == 2026-07-12T09:00 local (offset applied).
    const DAY1_START_MS: i64 = 20_646 * 86_400_000;

    fn clock_at(now_ms: i64) -> Arc<ManualClock> {
        Arc::new(ManualClock::new(now_ms, OFFSET_MS))
    }

    // --- round trip ------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_flush_and_read_back_round_trips_multiple_groups_with_nulls() {
        let dir = TempDir::new("roundtrip");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .expect("open should succeed");

        writer
            .append("g1", DAY1_START_MS, &[Some(21.5), None])
            .await
            .expect("append g1 row 1");
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(22.0), Some(1.0)])
            .await
            .expect("append g1 row 2");
        writer
            .append("g2", DAY1_START_MS, &[Some(101.25)])
            .await
            .expect("append g2 row 1");

        writer.flush().await.expect("flush should succeed");

        let files = list_data_files(dir.path()).expect("list should succeed");
        assert_eq!(files.len(), 1);

        let reader = TsReader::open(&files[0].path).await.expect("reader open");
        assert_eq!(reader.groups().len(), 2);

        let g1_samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 1_000)
            .await
            .expect("read_range g1");
        assert_eq!(g1_samples.len(), 2);
        assert_eq!(g1_samples[0].ptime_ms, DAY1_START_MS);
        assert_eq!(g1_samples[0].values, vec![Some(21.5), None]);
        assert_eq!(g1_samples[1].values, vec![Some(22.0), Some(1.0)]);

        let g2_samples = reader
            .read_range("g2", DAY1_START_MS, DAY1_START_MS)
            .await
            .expect("read_range g2");
        assert_eq!(g2_samples.len(), 1);
        assert_eq!(g2_samples[0].values, vec![Some(101.25)]);

        writer.close().await.expect("close should succeed");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reader_reports_column_metadata_matching_the_config() {
        let dir = TempDir::new("column-meta");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let g1 = reader.group("g1").expect("g1 present");
        assert_eq!(g1.table_name, "samples_1");
        assert_eq!(g1.columns.len(), 2);
        assert_eq!(g1.columns[0].column_name, "c1");
        assert_eq!(g1.columns[0].tag_key, "t1");
        assert_eq!(g1.columns[0].unit.as_deref(), Some("degC"));
        assert_eq!(g1.columns[0].decimals, 1);
        assert_eq!(g1.columns[1].column_name, "c2");
        assert_eq!(g1.columns[1].unit, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_range_columns_limits_projects_and_rejects_bad_input() {
        let dir = TempDir::new("read-range-columns");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        for i in 0..5i64 {
            let c2 = if i % 2 == 0 {
                Some(i as f64 * 10.0)
            } else {
                None
            };
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), c2])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let end = DAY1_START_MS + 4_000;
        // limit は行数を打ち切る（先頭から昇順）。
        let two = reader
            .read_range_columns("g1", &[0], DAY1_START_MS, end, 2)
            .await
            .unwrap();
        assert_eq!(
            two,
            vec![
                (DAY1_START_MS, vec![Some(0.0)]),
                (DAY1_START_MS + 1_000, vec![Some(1.0)])
            ]
        );
        // 射影: 2 列目だけ（NULL を含む）、要求順。
        let c2 = reader
            .read_range_columns("g1", &[1], DAY1_START_MS, end, 10)
            .await
            .unwrap();
        let vals: Vec<_> = c2.iter().map(|(_, v)| v[0]).collect();
        assert_eq!(vals, vec![Some(0.0), None, Some(20.0), None, Some(40.0)]);
        let both = reader
            .read_range_columns("g1", &[1, 0], DAY1_START_MS, end, 10)
            .await
            .unwrap();
        assert_eq!(both[2].1, vec![Some(20.0), Some(2.0)]);
        // 範囲は両端を含み、範囲外は除く。
        let inner = reader
            .read_range_columns("g1", &[0], DAY1_START_MS + 1_000, DAY1_START_MS + 3_000, 10)
            .await
            .unwrap();
        assert_eq!(inner.len(), 3);
        // 列なしなら ptime だけ。limit 0 は空。
        let ptime_only = reader
            .read_range_columns("g1", &[], DAY1_START_MS, end, 10)
            .await
            .unwrap();
        assert_eq!(ptime_only.len(), 5);
        assert!(ptime_only.iter().all(|(_, v)| v.is_empty()));
        let zero = reader
            .read_range_columns("g1", &[0], DAY1_START_MS, end, 0)
            .await
            .unwrap();
        assert!(zero.is_empty());
        let err = reader
            .read_range_columns("nope", &[0], 0, 1, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::UnknownGroup(_)), "{err:?}");
        let err = reader
            .read_range_columns("g1", &[9], 0, 1, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::Config(_)), "{err:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_range_bounds_are_inclusive_and_exclude_outside_values() {
        let dir = TempDir::new("range-bounds");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        for i in 0..5i64 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), None])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS + 1_000, DAY1_START_MS + 3_000)
            .await
            .unwrap();
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0].values[0], Some(1.0));
        assert_eq!(samples[2].values[0], Some(3.0));
    }

    // --- ptime collision / upsert (owner decision 2026-08-08, H4) ---------
    //
    // A clock regression (NTP sync, manual correction) can make a later
    // `append`'s `ptime_ms` collide with a `ptime` this file already has a
    // row for - across two separate flushes, or (a frozen/backward-jumping
    // clock ticking faster than anything drains the buffer) within the very
    // same buffered flush. Both must overwrite with the newest value, never
    // error, and never duplicate the row - see `writer.rs`'s module doc,
    // "Wall-clock-wins upsert on a `ptime` collision".

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn appending_the_same_ptime_twice_overwrites_the_stored_row() {
        let dir = TempDir::new("ptime-collision-across-flush");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .expect("first append at this ptime");
        writer.flush().await.unwrap();

        // A second append at the identical ptime_ms (as a clock regression
        // catching back up to an already-recorded moment would produce) must
        // succeed and overwrite, not fail on the PK.
        writer
            .append("g1", DAY1_START_MS, &[Some(99.0), Some(2.0)])
            .await
            .expect("colliding append must overwrite, not error");
        writer.flush().await.unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS)
            .await
            .unwrap();
        assert_eq!(
            samples.len(),
            1,
            "the second append must replace the row, not add a new one"
        );
        assert_eq!(samples[0].values, vec![Some(99.0), Some(2.0)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn same_ptime_within_one_flush_batch_last_value_wins() {
        let dir = TempDir::new("ptime-collision-same-batch");
        let clock = clock_at(DAY1_START_MS);
        // Buffer generously and never auto-flush on interval/row-count, so
        // every append below lands in the buffer together and reaches
        // `flush_locked` as one multi-row `INSERT ... VALUES` statement.
        let options = WriterOptions {
            max_buffered_rows: 1_000_000,
            flush_interval_ms: 3_600_000,
        };
        let writer = TsWriter::open_with_options(dir.path(), two_group_config(), clock, options)
            .await
            .unwrap();

        // Three ticks landing on the identical ptime, all still unflushed -
        // one INSERT statement, three colliding VALUES rows.
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(2.0), Some(20.0)])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(3.0), Some(30.0)])
            .await
            .expect("third colliding append in the same batch must not error");
        writer.flush().await.unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS)
            .await
            .unwrap();
        assert_eq!(
            samples.len(),
            1,
            "three colliding rows in one batch must resolve to exactly one row"
        );
        assert_eq!(
            samples[0].values,
            vec![Some(3.0), Some(30.0)],
            "the last row of the batch must win, exactly as if appended/flushed one at a time"
        );
    }

    /// The non-colliding rows in a batch that also contains a collision must
    /// be entirely unaffected - the upsert only ever touches the `ptime` it
    /// actually conflicts on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_batch_mixing_colliding_and_fresh_ptimes_only_overwrites_the_collision() {
        let dir = TempDir::new("ptime-collision-mixed-batch");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        // One fresh row, one collision, another fresh row - all buffered
        // together into a single flush.
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(11.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(999.0), Some(9.0)])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 2_000, &[Some(12.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 2_000)
            .await
            .unwrap();
        assert_eq!(samples.len(), 3, "no row should be lost or merged away");
        assert_eq!(
            samples[0].values,
            vec![Some(999.0), Some(9.0)],
            "the colliding ptime must reflect the newest write"
        );
        assert_eq!(samples[1].values, vec![Some(11.0), None]);
        assert_eq!(samples[2].values, vec![Some(12.0), None]);
    }

    /// A zero-tag group (`StoreConfig::validate` allows one - see
    /// `config.rs`) has no value column for `DO UPDATE SET` to reassign;
    /// `flush_locked` falls back to `DO NOTHING` there (see this module's
    /// doc comment) - this pins down that a colliding `ptime` in that shape
    /// of group still resolves to exactly one row rather than erroring on an
    /// empty `SET` list.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn appending_a_colliding_ptime_to_a_zero_tag_group_does_not_error() {
        let dir = TempDir::new("ptime-collision-zero-tag-group");
        let clock = clock_at(DAY1_START_MS);
        let config = StoreConfig {
            groups: vec![GroupConfig {
                key: "g0".to_string(),
                name: "Group 0".to_string(),
                period_ms: 1_000,
                tags: vec![],
            }],
        };
        let writer = TsWriter::open(dir.path(), config, clock).await.unwrap();

        writer.append("g0", DAY1_START_MS, &[]).await.unwrap();
        writer
            .append("g0", DAY1_START_MS, &[])
            .await
            .expect("colliding append to a zero-tag group must not error");
        writer.flush().await.unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g0", DAY1_START_MS, DAY1_START_MS)
            .await
            .unwrap();
        assert_eq!(
            samples.len(),
            1,
            "colliding ptime in a zero-tag group must not duplicate"
        );
    }

    // --- open()/reopen rotation -------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_with_same_config_appends_to_the_same_file() {
        let dir = TempDir::new("reopen-same-config");
        let clock = clock_at(DAY1_START_MS);

        let writer1 = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer1
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer1.close().await.unwrap();

        let writer2 = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        writer2
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        writer2.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(
            files.len(),
            1,
            "same config on the same day must not rotate"
        );

        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 1_000)
            .await
            .unwrap();
        assert_eq!(samples.len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reopen_with_a_different_config_rotates_to_the_next_sequence() {
        let dir = TempDir::new("reopen-diff-config");
        let clock = clock_at(DAY1_START_MS);

        let writer1 = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer1.close().await.unwrap();

        let mut changed_config = two_group_config();
        changed_config.groups[0].tags.push(tag("t_new", None, 0));
        let writer2 = TsWriter::open(dir.path(), changed_config, clock)
            .await
            .unwrap();
        writer2.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].seq, 1);
        assert_eq!(files[1].seq, 2);
        assert_eq!(files[0].date, files[1].date);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opening_a_third_time_with_the_original_config_rotates_again_rather_than_reusing_seq_1()
    {
        // The *latest* file for the day is what config-sameness is compared
        // against, not "any" same-day file - so returning to an earlier
        // config still moves forward rather than silently reusing -001
        // (which would risk two live schemas both claiming the same file).
        let dir = TempDir::new("reopen-thrice");
        let clock = clock_at(DAY1_START_MS);

        TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();

        let mut changed = two_group_config();
        changed.groups[0].tags.push(tag("t_new", None, 0));
        TsWriter::open(dir.path(), changed, clock.clone())
            .await
            .unwrap()
            .close()
            .await
            .unwrap();

        TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap()
            .close()
            .await
            .unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(
            files.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_rejects_an_invalid_config_without_touching_disk() {
        let dir = TempDir::new("open-invalid-config");
        let clock = clock_at(DAY1_START_MS);
        let empty_config = StoreConfig { groups: vec![] };
        let err = TsWriter::open(dir.path(), empty_config, clock)
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::Config(_)));
    }

    // --- #1304: 空のファイルの残骸 ----------------------------------------

    fn wide_config(tags: usize) -> StoreConfig {
        StoreConfig {
            groups: vec![GroupConfig {
                key: "wide".to_string(),
                name: "Wide".to_string(),
                period_ms: 1_000,
                tags: (0..tags).map(|i| tag(&format!("t{i}"), None, 0)).collect(),
            }],
        }
    }

    /// `create_schema` が 3 つの表を作った後で失敗する設定（試験だけの差し込み）。
    fn failing_config() -> StoreConfig {
        let mut config = wide_config(10);
        config.groups[0].key = schema::TEST_FAIL_CREATE_KEY.to_string();
        config
    }

    fn data_dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_create_schema_leaves_an_empty_file_the_next_open_initializes() {
        // create_schema が表を作った途中で失敗する（#1304 の筋書き。試験だけの差し込み）。
        // トランザクションが戻るので、ファイルは表の無いまま残る（名前で消すことはしない）。
        let dir = TempDir::new("create-schema-fails");
        let clock = clock_at(DAY1_START_MS);
        let err = TsWriter::open(dir.path(), failing_config(), clock.clone()).await;
        assert!(err.is_err(), "作成の途中の失敗で open は失敗する");
        let date = LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS);
        let name = schema::data_file_name(date, 1);
        assert!(
            data_dir_names(dir.path()).contains(&name),
            "表の無いファイルは残る"
        );
        let pool = schema::connect_readonly(&dir.path().join(&name))
            .await
            .unwrap();
        assert!(
            sqlx::query("SELECT name FROM sqlite_master LIMIT 1")
                .fetch_optional(&pool)
                .await
                .unwrap()
                .is_none(),
            "作りかけの表は残らない"
        );
        pool.close().await;

        // 失敗の原因が無い設定で open すると、同じ連番で作れる。
        let writer = TsWriter::open(dir.path(), wide_config(10), clock)
            .await
            .expect("原因が無ければ open できる");
        writer.close().await.unwrap();
        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].seq, 1, "残った空のファイルの連番を使う");
    }

    /// 本体と `-wal` のバイト列、`-wal`・`-shm` の有無（`-shm` の中身は読み手の接続でも
    /// 変わるので有無だけ）。
    fn file_set_snapshot(dir: &Path, name: &str) -> (Vec<u8>, Option<Vec<u8>>, bool) {
        let body = std::fs::read(dir.join(name)).unwrap();
        let wal = std::fs::read(dir.join(format!("{name}-wal"))).ok();
        let shm = dir.join(format!("{name}-shm")).exists();
        (body, wal, shm)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_schema_does_not_touch_a_file_in_use() {
        // #1304: 別の書き手が使っている初期化済みのファイルに作成の口が当たっても、
        // 何も書かずに AlreadyInitialized を返す（作成で失敗する設定でも試みない）。
        let dir = TempDir::new("in-use");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        for i in 0..3 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), None])
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();
        let date = LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS);
        let name = schema::data_file_name(date, 1);
        let before = file_set_snapshot(dir.path(), &name);

        let place = DataPlace::Path(dir.path().to_path_buf());
        let other = place.open_writable(&name).await.unwrap();
        let meta_before = schema::read_file_meta(&other.pool).await.unwrap();
        let outcome = schema::create_schema(
            &other.pool,
            &failing_config(),
            "other-hash",
            date,
            DAY1_START_MS,
        )
        .await
        .unwrap();
        assert_eq!(outcome, schema::SchemaInit::AlreadyInitialized);
        assert_eq!(
            schema::read_file_meta(&other.pool)
                .await
                .unwrap()
                .config_hash,
            meta_before.config_hash
        );
        // 設定が違うと、読み直してから次の連番へ進む（seq 1 には書かない）。
        let (next, seq) = init_or_adopt(
            &place,
            other,
            1,
            &wide_config(10),
            &compute_config_hash(&wide_config(10)),
            date,
            DAY1_START_MS,
        )
        .await
        .unwrap();
        assert_eq!(seq, 2);
        next.close().await;
        assert_eq!(
            file_set_snapshot(dir.path(), &name),
            before,
            "seq 1 は変わらない"
        );

        writer.close().await.unwrap();
        let reader = TsReader::open(&dir.path().join(&name)).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 10_000)
            .await
            .unwrap();
        assert_eq!(samples.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_creates_the_schema_in_an_existing_empty_file() {
        let dir = TempDir::new("empty-file-leftover");
        std::fs::create_dir_all(dir.path()).unwrap();
        let date = LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS);
        let name = schema::data_file_name(date, 1);
        // 表の無い空の SQLite ファイル（前回の失敗の残骸）を作る。
        let pool = schema::connect_writable(&dir.path().join(&name))
            .await
            .unwrap();
        pool.close().await;

        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .expect("空のファイルがあっても open できる");
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1, "同じ連番のファイルを使う");
        assert_eq!(files[0].seq, 1);
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 1_000)
            .await
            .unwrap();
        assert_eq!(samples.len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_still_rejects_a_file_with_other_tables_but_no_tstore_meta() {
        let dir = TempDir::new("foreign-file");
        std::fs::create_dir_all(dir.path()).unwrap();
        let date = LocalDate::from_epoch_ms(DAY1_START_MS, OFFSET_MS);
        let name = schema::data_file_name(date, 1);
        let pool = schema::connect_writable(&dir.path().join(&name))
            .await
            .unwrap();
        sqlx::query("CREATE TABLE other (x INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO other (x) VALUES (1), (2)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let body_before = std::fs::read(dir.path().join(&name)).unwrap();

        let err = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::Uninitialized(_)));
        // 閉じた直後の SQLite は空の `-wal`・`-shm` を残すことがあるので、`-shm` の有無は
        // 比べず、`-wal` は無いか空であることだけ確かめる（書かれていないことの確認）。
        assert_eq!(
            std::fs::read(dir.path().join(&name)).unwrap(),
            body_before,
            "他の表のあるファイルは変わらない"
        );
        let wal = match std::fs::read(dir.path().join(format!("{name}-wal"))) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => panic!("-wal を読めない: {e}"),
        };
        assert!(wal.is_empty(), "何も書かれていない");
        assert_eq!(list_data_files(dir.path()).unwrap().len(), 1);
    }

    // --- crash / WAL-recovery on reopen (H7 ②, docs/improvement-plan.md) --
    //
    // `TsWriter` deliberately has no `Drop` impl (see this module's doc
    // comment) - dropping one without calling `close()` first is exactly
    // what happens when the hosting process is killed: no graceful
    // `flush_locked()`, no `pool.close()`. What survives is whatever was
    // already committed to the WAL-mode file by an earlier `flush()` (see
    // `schema::connect_writable`'s `SqliteJournalMode::Wal`) - a committed
    // SQLite transaction is durable on disk the moment `COMMIT` returns,
    // independent of whether the connection that wrote it is later closed
    // gracefully or just dropped. Anything still sitting in `Inner::buffer`
    // at the moment of the drop never reached SQLite at all and is gone.

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn crash_drop_without_close_keeps_flushed_rows_and_loses_only_buffered() {
        let dir = TempDir::new("crash-reopen");
        // Fixed clock, never advanced: `maybe_flush`'s interval trigger
        // (`now_ms - last_flush_ms >= flush_interval_ms`) can therefore
        // never fire on its own - only the explicit `flush()` call below
        // (and the row-count threshold, which batch B also stays under)
        // decide what becomes durable before the simulated crash.
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();

        // Batch A: appended and explicitly flushed - must survive the crash.
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), Some(20.0)])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        // Batch B: appended but never flushed, and well under
        // `WriterOptions::default().max_buffered_rows` (500) so the
        // row-count auto-flush trigger does not fire either - these rows
        // must still be sitting in `Inner::buffer` at the moment of the
        // "crash" below.
        writer
            .append("g1", DAY1_START_MS + 2_000, &[Some(3.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 3_000, &[Some(4.0), None])
            .await
            .unwrap();

        // The "crash": drop without close(). No graceful flush, no
        // `pool.close()`.
        drop(writer);

        // Reopen exactly as `reopen_with_same_config_appends_to_the_same_file`
        // does: locate the (single, un-rotated) file on disk and read it
        // back with a fresh, independent `TsReader`.
        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1, "the crash must not have created a new file");
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader
            .read_range("g1", DAY1_START_MS, DAY1_START_MS + 3_000)
            .await
            .unwrap();

        assert_eq!(
            samples.len(),
            2,
            "only the flushed batch A rows must have survived the crash"
        );
        assert_eq!(samples[0].ptime_ms, DAY1_START_MS);
        assert_eq!(samples[0].values, vec![Some(1.0), None]);
        assert_eq!(samples[1].ptime_ms, DAY1_START_MS + 1_000);
        assert_eq!(samples[1].values, vec![Some(2.0), Some(20.0)]);
    }

    // --- runtime UTC-offset (DST-style) transition (H7 ③) -----------------
    //
    // `TsWriter::append` recomputes `today = LocalDate::from_epoch_ms
    // (clock.now_ms(), clock.utc_offset_ms())` from scratch on *every*
    // call and `Inner::rotate_if_needed` compares it against whatever file is currently open
    // (`self.current_date`) - it never caches the offset or assumes it is
    // constant for the writer's lifetime (see `clock.rs`'s doc comment on
    // why `utc_offset_ms()` is re-queried every time rather than cached).
    // That means a real DST transition (the OS's UTC offset changing
    // mid-session) must trigger a rotation exactly like an actual
    // local-midnight crossing would, even if `now_ms` itself barely moves.
    // This test isolates exactly that: only `set_utc_offset_ms` changes
    // between the two appends below - `now_ms` does not.
    //
    // Time math (also asserted below against the same `LocalDate::
    // from_epoch_ms` conversion `append` itself uses, so these
    // constants can never silently drift from what the writer actually
    // computes):
    //   NOW_MS          = 2026-07-12T14:30:00Z
    //                    = 20_646 days * 86_400_000 + 14h30m
    //   offset1 (+9h)   -> local 14:30 + 9:00  = 2026-07-12T23:30 -> D1 = 2026-07-12
    //   offset2 (+10h)  -> local 14:30 + 10:00 = 2026-07-13T00:30 -> D2 = 2026-07-13
    //   (offset1 -> offset2 is a +1h runtime shift, modeling a DST-style
    //   jump; with now_ms held fixed, that 1h alone pushes local time past
    //   midnight and crosses a local-date boundary by itself)

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_runtime_utc_offset_change_alone_rotates_across_the_local_date_it_crosses() {
        const NOW_MS: i64 = 20_646 * 86_400_000 + 14 * 3_600_000 + 30 * 60_000; // 2026-07-12T14:30:00Z
        const OFFSET2_MS: i64 = OFFSET_MS + 3_600_000; // +1h "DST-like" shift from OFFSET_MS (+9h)

        let d1 = LocalDate::from_epoch_ms(NOW_MS, OFFSET_MS);
        let d2 = LocalDate::from_epoch_ms(NOW_MS, OFFSET2_MS);
        assert_eq!(d1, LocalDate::new(2026, 7, 12));
        assert_eq!(d2, LocalDate::new(2026, 7, 13));
        assert_ne!(
            d1, d2,
            "the offset change must cross a local-date boundary for this test to prove anything"
        );

        let dir = TempDir::new("dst-offset-rotation");
        let clock = clock_at(NOW_MS); // Arc<ManualClock>, offset starts at OFFSET_MS (= d1's offset)
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();

        // Row 1: appended while the offset still resolves to D1.
        writer
            .append("g1", NOW_MS, &[Some(1.0), None])
            .await
            .unwrap();

        // The "DST transition" itself: now_ms is untouched, only the
        // runtime offset changes - isolates rotation's reaction to the
        // offset alone, independent of any clock advance.
        clock.set_utc_offset_ms(OFFSET2_MS);

        // Row 2: same call shape, but `rotate_if_needed` now computes D2 and
        // must rotate to a new file before this row is buffered against it.
        writer
            .append("g1", NOW_MS + 1_000, &[Some(2.0), Some(20.0)])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(
            files.len(),
            2,
            "the offset change must have rotated to a new dated file"
        );
        assert_eq!(files[0].date, d1);
        assert_eq!(files[1].date, d2);
        assert_eq!(files[0].seq, 1);
        assert_eq!(files[1].seq, 1, "a new local date starts back at seq 1");

        let day1_reader = TsReader::open(&files[0].path).await.unwrap();
        let day1_samples = day1_reader.read_range("g1", 0, i64::MAX).await.unwrap();
        assert_eq!(day1_samples.len(), 1, "row 1 must stay in D1's file");
        assert_eq!(day1_samples[0].ptime_ms, NOW_MS);
        assert_eq!(day1_samples[0].values, vec![Some(1.0), None]);

        let day2_reader = TsReader::open(&files[1].path).await.unwrap();
        let day2_samples = day2_reader.read_range("g1", 0, i64::MAX).await.unwrap();
        assert_eq!(
            day2_samples.len(),
            1,
            "row 2 must land in D2's file, not D1's"
        );
        assert_eq!(day2_samples[0].ptime_ms, NOW_MS + 1_000);
        assert_eq!(day2_samples[0].values, vec![Some(2.0), Some(20.0)]);
    }

    // --- day-crossing rotation --------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_across_local_midnight_rotates_to_a_new_dated_file() {
        let dir = TempDir::new("midnight-rotation");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        // Advance the clock's local date by one full day.
        clock.advance_ms(86_400_000);
        writer
            .append("g1", DAY1_START_MS + 86_400_000, &[Some(2.0), None])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert_ne!(files[0].date, files[1].date);
        assert_eq!(files[0].seq, 1);
        assert_eq!(files[1].seq, 1, "a new day starts back at seq 1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn midnight_rotation_flushes_the_outgoing_days_buffer_before_swapping_files() {
        let dir = TempDir::new("midnight-flush");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();

        // Buffered, NOT explicitly flushed - relies on rotation flushing it.
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();

        clock.advance_ms(86_400_000);
        writer
            .append("g1", DAY1_START_MS + 86_400_000, &[Some(2.0), None])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);

        let day1_reader = TsReader::open(&files[0].path).await.unwrap();
        let day1_samples = day1_reader
            .read_range("g1", 0, DAY1_START_MS + 1_000)
            .await
            .unwrap();
        assert_eq!(
            day1_samples.len(),
            1,
            "day 1's row must have been flushed into day 1's file, not lost or misfiled"
        );
    }

    // --- buffering ----------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn row_count_threshold_triggers_an_automatic_flush() {
        let dir = TempDir::new("row-threshold");
        let clock = clock_at(DAY1_START_MS);
        let options = WriterOptions {
            max_buffered_rows: 3,
            flush_interval_ms: 3_600_000, // effectively disabled for this test
        };
        let writer = TsWriter::open_with_options(dir.path(), two_group_config(), clock, options)
            .await
            .unwrap();

        for i in 0..3i64 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), None])
                .await
                .unwrap();
        }

        // Read via a *second*, independent reader without calling flush()
        // explicitly - proves the 3rd append auto-flushed.
        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let samples = reader.read_range("g1", 0, i64::MAX).await.unwrap();
        assert_eq!(samples.len(), 3);

        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flush_interval_threshold_triggers_an_automatic_flush() {
        let dir = TempDir::new("interval-threshold");
        let clock = clock_at(DAY1_START_MS);
        let options = WriterOptions {
            max_buffered_rows: 1_000_000, // effectively disabled for this test
            flush_interval_ms: 500,
        };
        let writer =
            TsWriter::open_with_options(dir.path(), two_group_config(), clock.clone(), options)
                .await
                .unwrap();

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();

        // Still under the interval - nothing flushed yet.
        clock.advance_ms(100);
        writer
            .append("g1", DAY1_START_MS + 1, &[Some(2.0), None])
            .await
            .unwrap();
        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        assert_eq!(reader.read_range("g1", 0, i64::MAX).await.unwrap().len(), 0);
        drop(reader);

        // Crosses the interval - this append should flush everything
        // buffered so far (both rows).
        clock.advance_ms(500);
        writer
            .append("g1", DAY1_START_MS + 2, &[Some(3.0), None])
            .await
            .unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        assert_eq!(reader.read_range("g1", 0, i64::MAX).await.unwrap().len(), 3);

        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_flushes_remaining_buffered_rows() {
        let dir = TempDir::new("close-flushes");
        let clock = clock_at(DAY1_START_MS);
        let options = WriterOptions {
            max_buffered_rows: 1_000_000,
            flush_interval_ms: 3_600_000,
        };
        let writer = TsWriter::open_with_options(dir.path(), two_group_config(), clock, options)
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        assert_eq!(reader.read_range("g1", 0, i64::MAX).await.unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flush_with_nothing_buffered_is_a_harmless_no_op() {
        let dir = TempDir::new("flush-empty");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        writer
            .flush()
            .await
            .expect("flushing nothing should be fine");
        writer
            .flush()
            .await
            .expect("flushing nothing twice should be fine");
        writer.close().await.unwrap();
    }

    // --- #424: the ptime/file-date contract ----------------------------
    //
    // Clock at DAY1_START_MS (2026-07-12T00:00Z, local 09:00 at +9h) -> the
    // open file is dated 2026-07-12, whose UTC day starts at DAY1_START_MS.
    // The contract window is [DAY1_START_MS - 24h, DAY1_START_MS + 48h)
    // (`crate::findable`'s closed form).

    const HOUR_MS: i64 = 3_600_000;

    type StoredRow = (LocalDate, i64, Vec<Option<f64>>);

    async fn all_rows(dir: &Path, group: &str) -> Vec<StoredRow> {
        let mut rows = Vec::new();
        for file in list_data_files(dir).unwrap() {
            let reader = TsReader::open(&file.path).await.unwrap();
            for sample in reader.read_range(group, i64::MIN, i64::MAX).await.unwrap() {
                rows.push((file.date, sample.ptime_ms, sample.values));
            }
        }
        rows
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_rejects_a_ptime_outside_the_file_date_window_and_accepts_its_edges() {
        let dir = TempDir::new("ptime-window");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        let file_date = LocalDate::new(2026, 7, 12);

        let lo = DAY1_START_MS - 24 * HOUR_MS;
        let hi = DAY1_START_MS + 48 * HOUR_MS; // exclusive
        for (ptime, ok) in [
            (lo - 1, false),
            (lo, true),
            (lo + 1, true),
            (DAY1_START_MS, true),
            (hi - 1, true),
            (hi, false),
            (hi + 1, false),
            (0, false),
            (-1, false),
            (i64::MIN, false),
            (i64::MAX, false),
        ] {
            let result = writer
                .append("g1", ptime, &[Some(ptime as f64), None])
                .await;
            if ok {
                result.unwrap_or_else(|e| panic!("ptime {ptime} should be accepted: {e}"));
            } else {
                match result {
                    Err(TstoreError::PtimeOutsideFileDate {
                        ptime_ms,
                        file_date: d,
                    }) => {
                        assert_eq!(ptime_ms, ptime);
                        assert_eq!(d, file_date);
                    }
                    other => panic!("ptime {ptime} should be rejected, got {other:?}"),
                }
            }
        }
        writer.close().await.unwrap();

        let rows = all_rows(dir.path(), "g1").await;
        let stored: Vec<i64> = rows.iter().map(|(_, p, _)| *p).collect();
        assert_eq!(stored, vec![lo, lo + 1, DAY1_START_MS, hi - 1]);
        assert!(rows.iter().all(|(d, _, _)| *d == file_date));
    }

    /// Rejection *without* a date change: nothing rotates, so the open file
    /// and the other buffered rows are exactly as before. (With a date
    /// change the rotation still happens first - see
    /// `a_rejected_append_after_a_date_change_still_rotates_first`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rejected_append_without_a_date_change_leaves_the_file_and_the_buffer_intact() {
        let dir = TempDir::new("ptime-reject-state");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open_with_options(
            dir.path(),
            two_group_config(),
            clock,
            WriterOptions {
                max_buffered_rows: 1_000,
                flush_interval_ms: i64::MAX,
            },
        )
        .await
        .unwrap();

        // Buffered, not yet flushed.
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g2", DAY1_START_MS, &[Some(2.0)])
            .await
            .unwrap();

        let err = writer
            .append("g1", DAY1_START_MS + 72 * HOUR_MS, &[Some(99.0), None])
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::PtimeOutsideFileDate { .. }));
        // Human-readable: names the file date, not a Debug dump.
        let message = err.to_string();
        assert!(message.contains("2026-07-12"), "{message}");

        // The writer keeps working, on the same file.
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(3.0), None])
            .await
            .unwrap();
        writer.close().await.unwrap();

        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1);
        let g1 = all_rows(dir.path(), "g1").await;
        assert_eq!(
            g1.iter().map(|(_, p, v)| (*p, v[0])).collect::<Vec<_>>(),
            vec![
                (DAY1_START_MS, Some(1.0)),
                (DAY1_START_MS + 1_000, Some(3.0))
            ]
        );
        let g2 = all_rows(dir.path(), "g2").await;
        assert_eq!(g2.len(), 1);
        assert_eq!(g2[0].2, vec![Some(2.0)]);
    }

    /// Rejection *with* a date change (#426 review): unflushed rows in the
    /// 7/12 file, clock moved to 7/15, then a 7/12 `ptime` is appended. The
    /// ordinary rotation runs before the check - the buffered rows are
    /// flushed to the 7/12 file and the writer switches to a 7/15 file - and
    /// only then is the row rejected. The rejected row is in neither file.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rejected_append_after_a_date_change_still_rotates_first() {
        let dir = TempDir::new("ptime-reject-rotate");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open_with_options(
            dir.path(),
            two_group_config(),
            clock.clone(),
            WriterOptions {
                max_buffered_rows: 1_000,
                flush_interval_ms: i64::MAX,
            },
        )
        .await
        .unwrap();

        // Buffered in the 7/12 file, not flushed.
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        assert_eq!(list_data_files(dir.path()).unwrap().len(), 1);

        // 7/15 local (+9h): three days later.
        clock.advance_ms(72 * HOUR_MS);
        let rejected_ptime = DAY1_START_MS + 2_000; // a 7/12 time
        let err = writer
            .append("g1", rejected_ptime, &[Some(99.0), None])
            .await
            .unwrap_err();
        match err {
            TstoreError::PtimeOutsideFileDate {
                ptime_ms,
                file_date,
            } => {
                assert_eq!(ptime_ms, rejected_ptime);
                assert_eq!(
                    file_date,
                    LocalDate::new(2026, 7, 15),
                    "judged against the post-rotation file"
                );
            }
            other => panic!("expected PtimeOutsideFileDate, got {other:?}"),
        }

        // Before close(): the rotation already flushed 7/12's buffer and
        // created the 7/15 file.
        let files = list_data_files(dir.path()).unwrap();
        let dates: Vec<LocalDate> = files.iter().map(|f| f.date).collect();
        assert_eq!(
            dates,
            vec![LocalDate::new(2026, 7, 12), LocalDate::new(2026, 7, 15)]
        );
        let day12 = TsReader::open(&files[0].path).await.unwrap();
        let day12_rows = day12.read_range("g1", i64::MIN, i64::MAX).await.unwrap();
        assert_eq!(
            day12_rows
                .iter()
                .map(|s| (s.ptime_ms, s.values[0]))
                .collect::<Vec<_>>(),
            vec![
                (DAY1_START_MS, Some(1.0)),
                (DAY1_START_MS + 1_000, Some(2.0))
            ],
            "the buffered rows were flushed to the 7/12 file by the rotation"
        );
        drop(day12);

        writer.close().await.unwrap();
        let rows = all_rows(dir.path(), "g1").await;
        assert!(
            rows.iter().all(|(_, p, _)| *p != rejected_ptime),
            "the rejected row must be in neither file: {rows:?}"
        );
        assert_eq!(rows.len(), 2);
    }

    /// The collector's write pattern - `ptime` read from the same clock that
    /// dates the file, `append` a moment later - is never rejected across a
    /// local-midnight crossing (under UTC offsets from -14h to +14h), a
    /// DST-style offset change in either direction, or a backward clock jump
    /// (NTP / manual correction) of any size. This is the "behavior does not
    /// change" half of #424.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn collection_style_appends_are_never_rejected() {
        for offset_h in [-14i64, -8, 0, 9, 14] {
            let offset = offset_h * HOUR_MS;
            let dir = TempDir::new("collection-style");
            // 2s before the local midnight that ends local 2026-07-12.
            let local_midnight_utc = DAY1_START_MS + 86_400_000 - offset;
            let clock = Arc::new(ManualClock::new(local_midnight_utc - 2_000, offset));
            let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
                .await
                .unwrap();

            let mut expected = 0usize;
            // One collection tick: read ptime, spend `lag_ms` reading the
            // PLC, then append.
            let tick = |lag_ms: i64| {
                let ptime = clock.now_ms();
                clock.advance_ms(lag_ms);
                ptime
            };

            // Across local midnight, including a sample taken before and
            // appended after it (lag up to 10s - a slow PLC read).
            for lag in [0, 100, 1_500, 10_000] {
                let ptime = tick(lag);
                writer
                    .append("g1", ptime, &[Some(1.0), None])
                    .await
                    .unwrap();
                expected += 1;
                clock.advance_ms(250);
            }

            // DST-style +1h then -1h offset change at local 23:30 (rotates
            // forward to the next local date's file, then back).
            clock.set_now_ms(local_midnight_utc + 86_400_000 - HOUR_MS / 2);
            let ptime = tick(100);
            writer
                .append("g1", ptime, &[Some(2.0), None])
                .await
                .unwrap();
            expected += 1;
            clock.set_utc_offset_ms(offset + HOUR_MS);
            let ptime = tick(100);
            writer
                .append("g1", ptime, &[Some(2.0), None])
                .await
                .unwrap();
            expected += 1;
            clock.set_utc_offset_ms(offset);
            let ptime = tick(100);
            writer
                .append("g1", ptime, &[Some(3.0), None])
                .await
                .unwrap();
            expected += 1;

            // Backward clock jumps: 1h, 23h, 3 days (each re-dates the file
            // from the same clock the sample's ptime comes from).
            for back in [HOUR_MS, 23 * HOUR_MS, 72 * HOUR_MS] {
                clock.advance_ms(-back);
                let ptime = tick(100);
                writer
                    .append("g1", ptime, &[Some(4.0), None])
                    .await
                    .unwrap();
                expected += 1;
            }
            writer.close().await.unwrap();

            // The scenario really crossed local midnight (7/12 -> 7/13) and
            // the DST step really rotated (7/13 -> 7/14).
            let dates: Vec<LocalDate> = list_data_files(dir.path())
                .unwrap()
                .into_iter()
                .map(|f| f.date)
                .collect();
            for d in [(2026, 7, 12), (2026, 7, 13), (2026, 7, 14)] {
                assert!(
                    dates.contains(&LocalDate::new(d.0, d.1, d.2)),
                    "offset {offset_h}h: {d:?} not in {dates:?}"
                );
            }

            let rows = all_rows(dir.path(), "g1").await;
            assert_eq!(rows.len(), expected, "offset {offset_h}h");
            for (date, ptime, _) in rows {
                assert!(
                    crate::findable::ptime_is_findable_in(date, ptime),
                    "offset {offset_h}h: row {ptime} in file {date:?}"
                );
            }
        }
    }

    // --- error cases -------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_to_unknown_group_is_an_error() {
        let dir = TempDir::new("unknown-group");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        let err = writer
            .append("no-such-group", DAY1_START_MS, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, TstoreError::UnknownGroup(g) if g == "no-such-group"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_with_wrong_value_count_is_an_error() {
        let dir = TempDir::new("wrong-value-count");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        let err = writer
            .append("g1", DAY1_START_MS, &[Some(1.0)]) // g1 expects 2 values
            .await
            .unwrap_err();
        match err {
            TstoreError::ValueCountMismatch {
                group_key,
                expected,
                actual,
            } => {
                assert_eq!(group_key, "g1");
                assert_eq!(expected, 2);
                assert_eq!(actual, 1);
            }
            other => panic!("expected ValueCountMismatch, got {other:?}"),
        }
    }

    // --- performance smoke (println only - not a CI failure condition) ---

    /// 32 groups x 8 tags, ~1 "second" of simulated 1s-period ticks per
    /// group batched together (32 x 8 = 256 tags total, matching
    /// recorder-requirements.md §3.1's v1 tag-count target) - prints elapsed
    /// wall time for the whole batch. Deliberately has no timing assertion:
    /// this is a smoke test for "does bulk buffered writing complete in a
    /// sane amount of time", not a CI performance gate (design instruction:
    /// "CI失敗条件にしない").
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn write_performance_smoke_32_groups_x_8_tags_x_1000_ticks() {
        let dir = TempDir::new("perf-smoke");
        let clock = clock_at(DAY1_START_MS);

        const GROUP_COUNT: usize = 32;
        const TAG_COUNT: usize = 8;
        const TICKS: i64 = 1_000;

        let groups = (0..GROUP_COUNT)
            .map(|g| GroupConfig {
                key: format!("g{g}"),
                name: format!("Group {g}"),
                period_ms: 1_000,
                tags: (0..TAG_COUNT)
                    .map(|t| tag(&format!("t{g}_{t}"), Some("unit"), 2))
                    .collect(),
            })
            .collect();
        let config = StoreConfig { groups };

        let writer = TsWriter::open(dir.path(), config, clock)
            .await
            .expect("open should succeed");

        let started = Instant::now();
        for tick in 0..TICKS {
            for g in 0..GROUP_COUNT {
                let values: Vec<Option<f64>> = (0..TAG_COUNT)
                    .map(|t| Some((g * TAG_COUNT + t) as f64 + tick as f64))
                    .collect();
                writer
                    .append(&format!("g{g}"), DAY1_START_MS + tick * 1_000, &values)
                    .await
                    .expect("append should succeed");
            }
        }
        writer.flush().await.expect("final flush should succeed");
        let elapsed = started.elapsed();

        let total_rows = GROUP_COUNT as i64 * TICKS;
        println!(
            "banto-tstore perf smoke: {GROUP_COUNT} groups x {TAG_COUNT} tags, {total_rows} rows \
             ({} appends) in {elapsed:?} ({:.1} appends/ms)",
            total_rows,
            total_rows as f64 / elapsed.as_millis().max(1) as f64
        );

        writer.close().await.expect("close should succeed");
    }

    // --- #538: flush の失敗で行を失わない / 1 文のバインド数 -----------------

    /// 書き込み側の接続に「samples_1 への INSERT を必ず失敗させる」トリガーを
    /// 付ける（ディスクフル・ロックなど flush が失敗する状況の代わり）。
    async fn break_inserts(writer: &TsWriter) {
        let inner = writer.inner.lock().await;
        sqlx::query(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON samples_1 \
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END",
        )
        .execute(&inner.pool)
        .await
        .expect("create trigger");
    }

    async fn repair_inserts(writer: &TsWriter) {
        let inner = writer.inner.lock().await;
        sqlx::query("DROP TRIGGER fail_insert")
            .execute(&inner.pool)
            .await
            .expect("drop trigger");
    }

    async fn read_g1(dir: &TempDir) -> Vec<(i64, Vec<Option<f64>>)> {
        let files = list_data_files(dir.path()).expect("list");
        let reader = TsReader::open(&files[0].path).await.expect("reader open");
        reader
            .read_range("g1", i64::MIN, i64::MAX)
            .await
            .expect("read_range")
            .into_iter()
            .map(|s| (s.ptime_ms, s.values))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_flush_keeps_rows_and_the_next_flush_writes_them_in_order() {
        let dir = TempDir::new("flush-failure-restore");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;
        writer
            .flush()
            .await
            .expect_err("flush must fail while inserts are broken");
        // 失敗のあとに来た行も、前の行の後ろに並ぶ。
        writer
            .append("g1", DAY1_START_MS + 2_000, &[Some(3.0), None])
            .await
            .unwrap();
        writer.flush().await.expect_err("still broken");
        repair_inserts(&writer).await;
        writer.flush().await.expect("flush succeeds after repair");

        let rows = read_g1(&dir).await;
        assert_eq!(
            rows.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
            vec![DAY1_START_MS, DAY1_START_MS + 1_000, DAY1_START_MS + 2_000]
        );
        assert_eq!(rows[0].1, vec![Some(1.0), None]);
        assert_eq!(rows[2].1, vec![Some(3.0), None]);
        assert_eq!(writer.dropped_rows(), 0);
        writer.close().await.unwrap();
    }

    // --- #1306: file_id / data_version ---------------------------------------

    async fn open_reader(dir: &TempDir) -> TsReader {
        let files = list_data_files(dir.path()).expect("list");
        TsReader::open(&files[0].path).await.expect("reader open")
    }

    async fn version_of(dir: &TempDir) -> Option<i64> {
        let reader = open_reader(dir).await;
        let v = reader.data_version().await.expect("data_version");
        reader.close().await;
        v
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn file_id_is_32_lowercase_hex_digits_and_differs_between_files() {
        let dir_a = TempDir::new("file-id-a");
        let dir_b = TempDir::new("file-id-b");
        let a = TsWriter::open(dir_a.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        let b = TsWriter::open(dir_b.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        let ra = open_reader(&dir_a).await;
        let rb = open_reader(&dir_b).await;
        let id_a = ra.file_id().expect("file_id").to_string();
        let id_b = rb.file_id().expect("file_id").to_string();
        for id in [&id_a, &id_b] {
            assert_eq!(id.len(), 32, "{id}");
            assert!(
                id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
                "{id}"
            );
        }
        assert_ne!(id_a, id_b);
        ra.close().await;
        rb.close().await;
        a.close().await.unwrap();
        b.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_version_advances_on_writing_flushes_including_upserts() {
        let dir = TempDir::new("data-version");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        assert_eq!(version_of(&dir).await, Some(0));

        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        let v1 = version_of(&dir).await.unwrap();
        assert!(v1 > 0, "行を書いたら増える: {v1}");

        // 空の flush では変わらない。
        writer.flush().await.unwrap();
        assert_eq!(version_of(&dir).await, Some(v1));

        // 同じ ptime の上書き（行数は変わらない）でも増える。
        writer
            .append("g1", DAY1_START_MS, &[Some(9.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        let v2 = version_of(&dir).await.unwrap();
        assert!(v2 > v1, "{v2} > {v1}");
        assert_eq!(read_g1(&dir).await.len(), 1);

        writer
            .append("g2", DAY1_START_MS + 1_000, &[Some(5.0)])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        assert!(version_of(&dir).await.unwrap() > v2);
        writer.close().await.unwrap();
    }

    /// 書き手を通さない直接の書き込み（旧版の書き手や手での編集のふり）でも、
    /// ファイルのトリガで版が進む（PR #1416 のレビュー）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_version_advances_on_direct_writes_that_bypass_the_writer() {
        let dir = TempDir::new("data-version-direct");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        writer.close().await.unwrap();

        let path = list_data_files(dir.path()).expect("list")[0].path.clone();
        let opts = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("direct open");

        let before = version_of(&dir).await.unwrap();
        sqlx::query(
            "INSERT INTO samples_1 (ptime, c1, c2) VALUES (?, 7.0, NULL) \
             ON CONFLICT(ptime) DO UPDATE SET c1 = excluded.c1, c2 = excluded.c2",
        )
        .bind(DAY1_START_MS)
        .execute(&pool)
        .await
        .unwrap();
        let after_upsert = version_of(&dir).await.unwrap();
        assert!(after_upsert > before, "{after_upsert} > {before}");

        sqlx::query("DELETE FROM samples_1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(version_of(&dir).await.unwrap() > after_upsert);
        pool.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn data_version_does_not_advance_when_the_flush_rolls_back() {
        let dir = TempDir::new("data-version-rollback");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();
        let v1 = version_of(&dir).await.unwrap();

        break_inserts(&writer).await;
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        writer.flush().await.expect_err("flush must fail");
        assert_eq!(version_of(&dir).await, Some(v1), "巻き戻ったら進まない");

        repair_inserts(&writer).await;
        writer.flush().await.unwrap();
        assert!(version_of(&dir).await.unwrap() > v1);
        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_file_without_file_id_and_data_version_opens_and_stays_without_them() {
        let dir = TempDir::new("data-version-legacy");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        {
            let inner = writer.inner.lock().await;
            sqlx::query("DELETE FROM tstore_meta WHERE key IN ('file_id', 'data_version')")
                .execute(&inner.pool)
                .await
                .unwrap();
            for suffix in ["ins", "upd", "del"] {
                // AssertSqlSafe: 固定の識別子だけ。
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "DROP TRIGGER samples_1_dv_{suffix}"
                )))
                .execute(&inner.pool)
                .await
                .unwrap();
            }
        }
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let reader = open_reader(&dir).await;
        assert_eq!(reader.file_id(), None);
        assert_eq!(reader.data_version().await.unwrap(), None);
        reader.close().await;
        writer.close().await.unwrap();
    }

    // --- #1306: 版と行を同じスナップショットで読む ---------------------------

    /// `group_key` の行を `limit` 行ずつ最後まで読む。
    async fn read_all_in_chunks(
        snapshot: &mut crate::reader::TsSnapshot<'_>,
        group_key: &str,
        limit: usize,
    ) -> Vec<crate::reader::Sample> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let chunk = snapshot
                .next_rows(group_key, after, limit)
                .await
                .expect("next_rows");
            let done = chunk.len() < limit;
            after = chunk.last().map(|s| s.ptime_ms).or(after);
            out.extend(chunk);
            if done {
                return out;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_reads_every_group_in_chunks_in_order_with_nulls() {
        let dir = TempDir::new("snapshot-chunks");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        for i in 0..5_i64 {
            let c2 = if i % 2 == 0 {
                None
            } else {
                Some(i as f64 * 10.0)
            };
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), c2])
                .await
                .unwrap();
        }
        for i in 0..3_i64 {
            let v = if i == 1 { None } else { Some(i as f64 + 0.5) };
            writer
                .append("g2", DAY1_START_MS + i * 100, &[v])
                .await
                .unwrap();
        }
        writer.flush().await.unwrap();

        let reader = open_reader(&dir).await;
        let expected_g1 = reader.read_range("g1", i64::MIN, i64::MAX).await.unwrap();
        let expected_g2 = reader.read_range("g2", i64::MIN, i64::MAX).await.unwrap();
        assert_eq!(expected_g1.len(), 5);
        assert_eq!(expected_g2.len(), 3);
        assert_eq!(expected_g1[0].values, vec![Some(0.0), None]);
        assert_eq!(expected_g2[1].values, vec![None]);

        let version = reader.data_version().await.unwrap();
        assert!(version.unwrap() > 0);
        let mut snapshot = reader.begin_snapshot().await.expect("begin_snapshot");
        assert_eq!(snapshot.data_version(), version);
        assert_eq!(
            read_all_in_chunks(&mut snapshot, "g1", 2).await,
            expected_g1
        );
        assert_eq!(
            read_all_in_chunks(&mut snapshot, "g2", 2).await,
            expected_g2
        );
        // 割り切れる大きさでも最後に空の 1 回で終わる。
        assert_eq!(
            read_all_in_chunks(&mut snapshot, "g2", 3).await,
            expected_g2
        );
        snapshot.finish().await.expect("finish");

        assert_eq!(reader.created_at_ms(), DAY1_START_MS);
        reader.close().await;
        writer.close().await.unwrap();
    }

    /// 開いた後に確定した書き込み（書き手の追記・上書き、書き手を通さない直接の書き込み）は
    /// 続きの読み取りにも版にも出ない。開き直せば見える。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_does_not_see_writes_committed_after_it_began() {
        let dir = TempDir::new("snapshot-isolation");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        for i in 0..4_i64 {
            writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), None])
                .await
                .unwrap();
        }
        writer
            .append("g2", DAY1_START_MS, &[Some(1.0)])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let reader = open_reader(&dir).await;
        let before_g1 = reader.read_range("g1", i64::MIN, i64::MAX).await.unwrap();
        let before_g2 = reader.read_range("g2", i64::MIN, i64::MAX).await.unwrap();

        let mut snapshot = reader.begin_snapshot().await.expect("begin_snapshot");
        let v0 = snapshot.data_version().expect("version");
        let first = snapshot.next_rows("g1", None, 2).await.unwrap();
        assert_eq!(first, before_g1[..2].to_vec());

        // 書き手で: 後ろの行の上書きと追記。
        writer
            .append("g1", DAY1_START_MS + 3_000, &[Some(99.0), Some(1.0)])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 10_000, &[Some(10.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        // 書き手を通さずに: 後ろの行の書き換えと g2 への追記。
        let path = list_data_files(dir.path()).expect("list")[0].path.clone();
        let opts = sqlx::sqlite::SqliteConnectOptions::new().filename(&path);
        let direct = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .expect("direct open");
        sqlx::query("UPDATE samples_1 SET c2 = 5.0 WHERE ptime = ?")
            .bind(DAY1_START_MS + 2_000)
            .execute(&direct)
            .await
            .unwrap();
        sqlx::query("INSERT INTO samples_2 (ptime, c1) VALUES (?, 2.0)")
            .bind(DAY1_START_MS + 100)
            .execute(&direct)
            .await
            .unwrap();
        direct.close().await;

        // 同じ reader の別の接続からは新しい版が見える。
        let latest = reader.data_version().await.unwrap().unwrap();
        assert!(latest > v0, "{latest} > {v0}");

        let after = first.last().map(|s| s.ptime_ms);
        let rest = snapshot.next_rows("g1", after, 100).await.unwrap();
        assert_eq!(rest, before_g1[2..].to_vec());
        assert_eq!(
            snapshot.next_rows("g2", None, 100).await.unwrap(),
            before_g2
        );
        assert_eq!(snapshot.data_version(), Some(v0));
        snapshot.finish().await.expect("finish");

        let mut fresh = reader.begin_snapshot().await.expect("begin_snapshot");
        assert_eq!(fresh.data_version(), Some(latest));
        let g1 = read_all_in_chunks(&mut fresh, "g1", 2).await;
        assert_eq!(g1.len(), 5);
        assert_eq!(g1[2].values, vec![Some(2.0), Some(5.0)]);
        assert_eq!(g1[3].values, vec![Some(99.0), Some(1.0)]);
        assert_eq!(g1[4].ptime_ms, DAY1_START_MS + 10_000);
        assert_eq!(fresh.next_rows("g2", None, 100).await.unwrap().len(), 2);
        fresh.finish().await.expect("finish");

        reader.close().await;
        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_of_a_file_without_data_version_has_none_and_reads_rows() {
        let dir = TempDir::new("snapshot-legacy");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        {
            let inner = writer.inner.lock().await;
            sqlx::query("DELETE FROM tstore_meta WHERE key IN ('file_id', 'data_version')")
                .execute(&inner.pool)
                .await
                .unwrap();
        }
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer.flush().await.unwrap();

        let reader = open_reader(&dir).await;
        let mut snapshot = reader.begin_snapshot().await.expect("begin_snapshot");
        assert_eq!(snapshot.data_version(), None);
        let rows = snapshot.next_rows("g1", None, 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].values, vec![Some(1.0), None]);
        snapshot.finish().await.expect("finish");
        reader.close().await;
        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_snapshot_rejects_an_unknown_group() {
        let dir = TempDir::new("snapshot-unknown");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        let reader = open_reader(&dir).await;
        let mut snapshot = reader.begin_snapshot().await.expect("begin_snapshot");
        let err = snapshot.next_rows("nope", None, 10).await.unwrap_err();
        assert!(
            matches!(err, TstoreError::UnknownGroup(ref k) if k == "nope"),
            "{err:?}"
        );
        snapshot.finish().await.expect("finish");
        reader.close().await;
        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overflowing_the_retention_cap_drops_the_oldest_rows_and_counts_them() {
        let dir = TempDir::new("flush-failure-cap");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        // g1 は 1 行 3 セル。上限 30 セル、超えたら 27 セル（= 9 行）まで捨てる。
        writer.set_max_retained_cells(30).await;
        break_inserts(&writer).await;

        // 10 行目で 30 セルちょうど（上限内）。11 行目で超えて古い方から
        // 9 行まで減る。失敗の最中でも append 自体は行をバッファに入れる
        // （flush のしきい値に達したときだけ Err が返る）ので、結果は捨てる。
        for i in 0..11 {
            let _ = writer
                .append("g1", DAY1_START_MS + i * 1_000, &[Some(i as f64), None])
                .await;
        }
        assert_eq!(writer.dropped_rows(), 2, "11 rows - 9 kept = 2 dropped");

        repair_inserts(&writer).await;
        writer.flush().await.expect("flush after repair");
        let rows = read_g1(&dir).await;
        // 古い 2 行（i = 0, 1）が捨てられ、新しい 9 行が残る。
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[0].0, DAY1_START_MS + 2_000);
        assert_eq!(rows[8].0, DAY1_START_MS + 10_000);
        writer.close().await.unwrap();
    }

    #[test]
    fn rows_per_statement_keeps_binds_within_the_limit_at_the_boundary() {
        for columns in [0usize, 1, 2, 9, 99, 255, 1_000, 2_000, 32_765] {
            let rows = rows_per_statement(columns);
            let binds_per_row = columns + 1;
            assert!(rows >= 1);
            if rows > 1 {
                assert!(rows * binds_per_row <= MAX_SQL_BINDS_PER_STATEMENT);
                // もう 1 行足すと上限を超える（= 区切りが必要以上に細かくない）。
                assert!((rows + 1) * binds_per_row > MAX_SQL_BINDS_PER_STATEMENT);
            }
        }
        // 列 1 本 = 2 バインド/行 -> 16383 行で 32766 ちょうど。
        assert_eq!(rows_per_statement(1), 16_383);
        // 1 行だけで上限を超える列数でも 0 行にはならない（最低 1 行）。
        assert_eq!(rows_per_statement(40_000), 1);
    }

    fn one_column_config() -> StoreConfig {
        StoreConfig {
            groups: vec![GroupConfig {
                key: "g1".to_string(),
                name: "Group 1".to_string(),
                period_ms: 1,
                tags: vec![tag("t1", None, 0)],
            }],
        }
    }

    /// 1 回の flush が 1 文の上限（16383 行 x 2 バインド = 32766）ちょうどと、
    /// それを 1 行超える数のどちらでも、全行が書かれる。区切りが無いと後者
    /// が `too many SQL variables` で失敗する。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_flush_at_and_just_over_the_bind_limit_writes_every_row() {
        for rows in [16_383usize, 16_384] {
            let dir = TempDir::new(&format!("bind-limit-{rows}"));
            let clock = clock_at(DAY1_START_MS);
            let options = WriterOptions {
                max_buffered_rows: usize::MAX,
                flush_interval_ms: i64::MAX,
            };
            let writer =
                TsWriter::open_with_options(dir.path(), one_column_config(), clock, options)
                    .await
                    .unwrap();
            for i in 0..rows {
                writer
                    .append("g1", DAY1_START_MS + i as i64, &[Some(i as f64)])
                    .await
                    .unwrap();
            }
            writer.flush().await.expect("flush should chunk the INSERT");
            let stored = read_g1(&dir).await;
            assert_eq!(stored.len(), rows);
            assert_eq!(stored[rows - 1].1, vec![Some((rows - 1) as f64)]);
            writer.close().await.unwrap();
        }
    }

    // --- #538 レビュー: 保持削除との協調 / 捨てる行の選び方 -----------------

    /// `plan_prune` は `prune_files` と同じ判定で、何も消さない。失敗した
    /// 切り替えで開いたままの日付は予行でも「残す」に入る。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plan_prune_matches_prune_files_and_deletes_nothing() {
        let dir = TempDir::new("plan-pinned");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;
        clock.advance_ms(3 * 86_400_000);
        writer
            .append("g1", DAY1_START_MS + 3 * 86_400_000, &[Some(2.0), None])
            .await
            .expect_err("rotation flush must fail");
        let today = LocalDate::from_epoch_ms(clock.now_ms(), OFFSET_MS);
        let day1_file = list_data_files(dir.path()).unwrap()[0].path.clone();

        let plan = writer.plan_prune(1, today).await.unwrap();
        assert!(
            plan.deleted.is_empty(),
            "予行も開いている日付は消す側に入れない"
        );
        assert!(day1_file.exists());
        // 素の plan_prune は消す側に入れる（ここが食い違うのが #541 の P2）。
        assert_eq!(
            crate::files::plan_prune(dir.path(), 1, today)
                .unwrap()
                .deleted
                .len(),
            1
        );
        let report = writer.prune_files(1, today).await.unwrap();
        assert_eq!(report.deleted.len(), plan.deleted.len());
    }

    /// ライターが古い日付のファイルを開いたまま（切り替えの flush が失敗）の間は、
    /// 保持日数が小さくてもそのファイルを消さない。回復して切り替わったあとは
    /// 消せる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prune_keeps_the_file_the_writer_still_holds_until_rotation_succeeds() {
        let dir = TempDir::new("prune-pinned");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;

        // 3 日進める。切り替え前の flush が失敗するので、ライターは 1 日目の
        // ファイルを開いたまま、未書き込みの行を持ち続ける。
        clock.advance_ms(3 * 86_400_000);
        let later = DAY1_START_MS + 3 * 86_400_000;
        writer
            .append("g1", later, &[Some(2.0), None])
            .await
            .expect_err("rotation flush must fail");
        let today = LocalDate::from_epoch_ms(clock.now_ms(), OFFSET_MS);
        let day1_file = list_data_files(dir.path()).unwrap()[0].path.clone();

        let report = writer.prune_files(1, today).await.unwrap();
        assert!(report.deleted.is_empty(), "開いている日付は消さない");
        assert!(day1_file.exists());

        // 回復 -> 切り替えが成功して未書き込みの行が 1 日目のファイルへ書かれる。
        repair_inserts(&writer).await;
        writer
            .append("g1", later, &[Some(2.0), None])
            .await
            .expect("rotation succeeds after repair");
        let report = writer.prune_files(1, today).await.unwrap();
        assert_eq!(report.deleted, vec![day1_file.clone()]);
        assert!(!day1_file.exists(), "切り替え後は消せる");
        writer.close().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn directory_backed_prune_callback_receives_the_pinned_date() {
        let dir = TempDir::new("prune-callback-pinned");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock)
            .await
            .unwrap();
        let file = list_data_files(dir.path()).unwrap().remove(0);
        let today = LocalDate::new(file.date.year, file.date.month, file.date.day + 3);
        let report = writer
            .prune_files_with(0, today, |days, date, pinned| {
                Ok(crate::files::plan_prune_candidates(
                    vec![file.clone()],
                    days,
                    date,
                    pinned,
                ))
            })
            .await
            .unwrap();
        assert!(report.deleted.is_empty());
        assert_eq!(report.kept, vec![file.path.clone()]);
        assert!(file.path.exists());
        writer.close().await.unwrap();
    }

    /// 時計の巻き戻し（ptime が単調でない）でも、捨てるのは挿入順ではなく
    /// ptime が本当に古い行。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overflow_drops_the_truly_oldest_ptime_even_when_ptime_goes_backwards() {
        let dir = TempDir::new("cap-nonmonotonic");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), one_column_config(), clock)
            .await
            .unwrap();
        writer.set_max_retained_cells(8).await; // 1 行 2 セル -> 4 行まで、超えたら 3 行へ
        break_inserts(&writer).await;
        for i in (1..=5).rev() {
            let _ = writer
                .append("g1", DAY1_START_MS + i, &[Some(i as f64)])
                .await;
        }
        assert_eq!(writer.dropped_rows(), 2);
        repair_inserts(&writer).await;
        writer.flush().await.unwrap();
        let rows = read_g1(&dir).await;
        assert_eq!(
            rows.iter()
                .map(|(p, _)| *p - DAY1_START_MS)
                .collect::<Vec<_>>(),
            vec![3, 4, 5],
            "ptime 1 と 2 が捨てられ、3 4 5 が残る"
        );
        writer.close().await.unwrap();
    }

    /// グループが多く、大きく溢れても、全体で上限内に収まり、残った行は全部
    /// 書ける（グループごとの走査を繰り返す実装では桁違いに遅くなる形）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_large_overflow_across_many_groups_keeps_within_the_cap() {
        const GROUPS: usize = 200;
        const ROWS_PER_GROUP: i64 = 50;
        let dir = TempDir::new("cap-many-groups");
        let clock = clock_at(DAY1_START_MS);
        let config = StoreConfig {
            groups: (0..GROUPS)
                .map(|g| GroupConfig {
                    key: format!("m{g}"),
                    name: format!("M {g}"),
                    period_ms: 1_000,
                    tags: vec![tag(&format!("t{g}"), None, 0)],
                })
                .collect(),
        };
        let writer = TsWriter::open_with_options(
            dir.path(),
            config,
            clock,
            WriterOptions {
                max_buffered_rows: usize::MAX,
                flush_interval_ms: i64::MAX,
            },
        )
        .await
        .unwrap();
        let cap_cells = 4_000;
        writer.set_max_retained_cells(cap_cells).await;
        for i in 0..ROWS_PER_GROUP {
            for g in 0..GROUPS {
                writer
                    .append(&format!("m{g}"), DAY1_START_MS + i * 1_000, &[Some(1.0)])
                    .await
                    .unwrap();
            }
        }
        let total = GROUPS as u64 * ROWS_PER_GROUP as u64;
        let dropped = writer.dropped_rows();
        assert!(dropped > 0);
        let kept = total - dropped;
        assert!(kept * 2 <= cap_cells as u64, "残りは上限内: {kept} 行");
        writer.flush().await.expect("flush writes what is left");
        let files = list_data_files(dir.path()).unwrap();
        let reader = TsReader::open(&files[0].path).await.unwrap();
        let mut stored = 0u64;
        for g in 0..GROUPS {
            stored += reader
                .read_range(&format!("m{g}"), i64::MIN, i64::MAX)
                .await
                .unwrap()
                .len() as u64;
        }
        assert_eq!(stored, kept);
        writer.close().await.unwrap();
    }

    // --- #542: 日付の切り替えの flush が失敗している間の新しい日付の行 ---------

    const DAY_MS: i64 = 86_400_000;

    fn day(n: i64) -> LocalDate {
        LocalDate::from_epoch_ms(DAY1_START_MS + n * DAY_MS, OFFSET_MS)
    }

    fn file_dates(dir: &Path) -> Vec<LocalDate> {
        list_data_files(dir)
            .unwrap()
            .iter()
            .map(|f| f.date)
            .collect()
    }

    /// 切り替えの flush の失敗は書き込みの失敗（`Storage`、行は溜めた）で、
    /// 検証のエラー（行を溜めない）ではない。
    fn assert_storage_failure(result: Result<(), TstoreError>) {
        match result {
            Err(TstoreError::Storage(_)) => {}
            other => panic!("expected a Storage error (row buffered), got {other:?}"),
        }
    }

    /// 日付の変わり目で前の日付の flush が失敗し続けても、新しい日付の行は
    /// 日付ごとに溜まる。回復したら、前の日付の行は前の日付のファイルへ、
    /// 新しい日付の行は新しい日付のファイルへ、それぞれ元の順に書かれ、
    /// 何も失わない。2 回日付をまたいだ（3 日分）場合も同じ。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rotation_flush_failure_buffers_new_date_rows_and_writes_every_date_after_recovery() {
        let dir = TempDir::new("rotation-failure-buffer");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;

        // 2 日目: 切り替えの flush が失敗する。行は溜まり、失敗は返る。
        clock.advance_ms(DAY_MS);
        let d2 = DAY1_START_MS + DAY_MS;
        for i in 0..3 {
            assert_storage_failure(
                writer
                    .append("g1", d2 + i * 1_000, &[Some(20.0 + i as f64), None])
                    .await,
            );
        }
        assert_storage_failure(writer.append("g2", d2, &[Some(200.0)]).await);
        // 3 日目: まだ失敗している。
        clock.advance_ms(DAY_MS);
        let d3 = DAY1_START_MS + 2 * DAY_MS;
        assert_storage_failure(writer.append("g1", d3, &[Some(30.0), None]).await);
        writer.flush().await.expect_err("flush still fails");
        assert_eq!(
            file_dates(dir.path()),
            vec![day(0)],
            "切り替えはまだ起きていない"
        );

        repair_inserts(&writer).await;
        writer
            .append("g1", d3 + 1_000, &[Some(31.0), None])
            .await
            .expect("rotation succeeds after repair");
        let counter = writer.dropped_rows.clone();
        writer.close().await.unwrap();

        let g1 = all_rows(dir.path(), "g1").await;
        assert_eq!(
            g1.iter()
                .map(|(d, p, v)| (*d, *p, v[0]))
                .collect::<Vec<_>>(),
            vec![
                (day(0), DAY1_START_MS, Some(1.0)),
                (day(0), DAY1_START_MS + 1_000, Some(2.0)),
                (day(1), d2, Some(20.0)),
                (day(1), d2 + 1_000, Some(21.0)),
                (day(1), d2 + 2_000, Some(22.0)),
                (day(2), d3, Some(30.0)),
                (day(2), d3 + 1_000, Some(31.0)),
            ]
        );
        let g2 = all_rows(dir.path(), "g2").await;
        assert_eq!(g2, vec![(day(1), d2, vec![Some(200.0)])]);
        assert_eq!(file_dates(dir.path()), vec![day(0), day(1), day(2)]);
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    /// 失敗が続いて上限を超えたら、日付をまたいで ptime の古い行から捨てて
    /// 数える。前の日付の行が全部捨てられても、回復後の切り替えは進む。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rotation_failure_past_the_cap_drops_the_oldest_rows_across_dates() {
        let dir = TempDir::new("rotation-failure-cap");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        // g1 は 1 行 3 セル。上限 30 セル、超えたら 27 セル（= 9 行）まで捨てる。
        writer.set_max_retained_cells(30).await;
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;

        clock.advance_ms(DAY_MS);
        let d2 = DAY1_START_MS + DAY_MS;
        // 1 + 10 = 11 行で上限を超え、古い 2 行（1 日目の 1 行と 2 日目の
        // 最初の 1 行）を捨てる。
        for i in 0..10 {
            assert_storage_failure(
                writer
                    .append("g1", d2 + i * 1_000, &[Some(i as f64), None])
                    .await,
            );
        }
        assert_eq!(writer.dropped_rows(), 2);

        repair_inserts(&writer).await;
        writer.flush().await.expect("flush after repair");
        let g1 = all_rows(dir.path(), "g1").await;
        assert_eq!(
            g1.iter().map(|(d, p, _)| (*d, *p)).collect::<Vec<_>>(),
            (1..10)
                .map(|i| (day(1), d2 + i * 1_000))
                .collect::<Vec<_>>(),
            "1 日目の行と 2 日目の最初の行が捨てられ、残り 9 行が 2 日目のファイルにある"
        );
        assert_eq!(writer.dropped_rows(), 2);
        writer.close().await.unwrap();
    }

    /// 失敗している間の保持削除は、開いている日付だけでなく、未書き込みの行が
    /// ある日付（ここでは前の実行で作られた 2 日目のファイル）も消さない。
    /// 回復して書き終えたあとは、通常どおり消せる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prune_during_rotation_failure_keeps_every_date_with_buffered_rows() {
        let dir = TempDir::new("rotation-failure-prune");
        // 2 日目のファイルが先にある（前の実行の名残など、同じ構成）。
        let earlier = TsWriter::open(
            dir.path(),
            two_group_config(),
            clock_at(DAY1_START_MS + DAY_MS),
        )
        .await
        .unwrap();
        earlier
            .append("g1", DAY1_START_MS + DAY_MS, &[Some(9.0), None])
            .await
            .unwrap();
        earlier.close().await.unwrap();

        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;
        clock.advance_ms(DAY_MS);
        let d2 = DAY1_START_MS + DAY_MS + 1_000;
        assert_storage_failure(writer.append("g1", d2, &[Some(2.0), None]).await);
        clock.advance_ms(3 * DAY_MS);
        let d5 = DAY1_START_MS + 4 * DAY_MS;
        assert_storage_failure(writer.append("g1", d5, &[Some(5.0), None]).await);

        let today = day(4);
        let files = list_data_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        // 素の判定なら 1 日目と 2 日目の両方が消える。
        assert_eq!(
            crate::files::plan_prune(dir.path(), 1, today)
                .unwrap()
                .deleted
                .len(),
            2
        );
        let plan = writer.plan_prune(1, today).await.unwrap();
        assert!(plan.deleted.is_empty(), "予行も未書き込みの日付を残す");
        let report = writer.prune_files(1, today).await.unwrap();
        assert!(report.deleted.is_empty(), "未書き込みの日付は消さない");
        assert!(files.iter().all(|f| f.path.exists()));

        repair_inserts(&writer).await;
        writer.flush().await.expect("flush after repair");
        let g1 = all_rows(dir.path(), "g1").await;
        assert_eq!(
            g1.iter().map(|(d, p, _)| (*d, *p)).collect::<Vec<_>>(),
            vec![
                (day(0), DAY1_START_MS),
                (day(1), DAY1_START_MS + DAY_MS),
                (day(1), d2),
                (day(4), d5),
            ]
        );
        let report = writer.prune_files(1, today).await.unwrap();
        assert_eq!(
            report.deleted,
            vec![files[0].path.clone(), files[1].path.clone()],
            "書き終えたあとは消せる"
        );
        writer.close().await.unwrap();
    }

    /// 失敗している間の `flush` は失敗を返し、行は残す（共有中の停止の経路）。
    /// `close` は最後にもう一度書こうとし、書けなければ書けなかった行を
    /// `dropped_rows` のカウンタに足してからエラーを返す。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_during_rotation_failure_counts_the_rows_it_could_not_write() {
        let dir = TempDir::new("rotation-failure-close");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), two_group_config(), clock.clone())
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(1.0), None])
            .await
            .unwrap();
        writer
            .append("g1", DAY1_START_MS + 1_000, &[Some(2.0), None])
            .await
            .unwrap();
        break_inserts(&writer).await;
        clock.advance_ms(DAY_MS);
        let d2 = DAY1_START_MS + DAY_MS;
        for i in 0..3 {
            assert_storage_failure(
                writer
                    .append("g1", d2 + i * 1_000, &[Some(i as f64), None])
                    .await,
            );
        }
        writer.flush().await.expect_err("flush fails while broken");
        assert_eq!(writer.dropped_rows(), 0, "flush の失敗では行を捨てない");

        let counter = writer.dropped_rows.clone();
        writer
            .close()
            .await
            .expect_err("close reports the final flush failure");
        assert_eq!(
            counter.load(Ordering::Relaxed),
            5,
            "1 日目の 2 行と 2 日目の 3 行が書けなかった"
        );
    }

    /// 回復したら、失敗の間に溜めた新しい日付の行を書いてから、そのまま
    /// 新しい日付のファイルに続けて書ける（切り替え後の通常の flush）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_recovery_the_writer_keeps_appending_to_the_new_date_in_order() {
        let dir = TempDir::new("rotation-failure-continue");
        let clock = clock_at(DAY1_START_MS);
        let options = WriterOptions {
            max_buffered_rows: 2,
            flush_interval_ms: i64::MAX,
        };
        let writer =
            TsWriter::open_with_options(dir.path(), one_column_config(), clock.clone(), options)
                .await
                .unwrap();
        writer
            .append("g1", DAY1_START_MS, &[Some(0.0)])
            .await
            .unwrap();
        break_inserts(&writer).await;
        clock.advance_ms(DAY_MS);
        let d2 = DAY1_START_MS + DAY_MS;
        for i in 0..4 {
            assert_storage_failure(writer.append("g1", d2 + i, &[Some(i as f64)]).await);
        }
        repair_inserts(&writer).await;
        for i in 4..8 {
            writer
                .append("g1", d2 + i, &[Some(i as f64)])
                .await
                .expect("appends succeed after recovery");
        }
        writer.close().await.unwrap();
        let g1 = all_rows(dir.path(), "g1").await;
        assert_eq!(
            g1.iter().map(|(d, p, _)| (*d, *p)).collect::<Vec<_>>(),
            std::iter::once((day(0), DAY1_START_MS))
                .chain((0..8).map(|i| (day(1), d2 + i)))
                .collect::<Vec<_>>()
        );
    }

    // --- 列を挟む書き手（docs/crates/banto-collect-save-queue-design.md） ----

    fn queued(ptime_ms: i64, file_date: LocalDate, values: &[Option<f64>]) -> QueuedRow<'_> {
        QueuedRow {
            group_key: "g1",
            ptime_ms,
            values,
            file_date,
            queued_at: Instant::now(),
        }
    }

    /// 行き先は渡した日付で決まり、書く時点の時計では決まらない。#424 の判定もその日付。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn append_queued_uses_the_given_date_for_the_file_and_the_ptime_check() {
        let dir = TempDir::new("queued-date");
        let clock = clock_at(DAY1_START_MS);
        let writer = TsWriter::open(dir.path(), one_column_config(), clock.clone())
            .await
            .unwrap();
        // 保存が遅れて、時計はもう 3 日先。
        clock.advance_ms(3 * DAY_MS);
        let v = [Some(1.0)];
        writer
            .append_queued(queued(DAY1_START_MS, day(0), &v), || {})
            .await
            .expect("その日の行として書ける");
        writer
            .append_queued(queued(DAY1_START_MS + DAY_MS, day(1), &v), || {})
            .await
            .expect("次の日");
        // 時計が戻った後に入れた行は、前の日のファイルへ戻る。同じ刻みは後の値が勝つ。
        writer
            .append_queued(queued(DAY1_START_MS, day(0), &[Some(2.0)]), || {})
            .await
            .expect("戻った日");
        let mut called = false;
        let err = writer
            .append_queued(queued(DAY1_START_MS, day(3), &v), || called = true)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            TstoreError::PtimeOutsideFileDate { file_date, .. } if file_date == day(3)
        ));
        assert!(!called, "断った行では呼ばない");
        writer.close().await.unwrap();
        assert_eq!(
            all_rows(dir.path(), "g1").await,
            vec![
                (day(0), DAY1_START_MS, vec![Some(2.0)]),
                (day(1), DAY1_START_MS + DAY_MS, vec![Some(1.0)]),
            ]
        );
    }

    /// 書き出しが止まっている間も状態は待たずに読め、`on_buffered` はその前に呼ばれている。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_status_is_readable_while_a_flush_is_stuck() {
        use sqlx::Connection;
        let dir = TempDir::new("status-stuck");
        let options = WriterOptions {
            max_buffered_rows: 1,
            flush_interval_ms: i64::MAX,
        };
        let writer = Arc::new(
            TsWriter::open_with_options(
                dir.path(),
                one_column_config(),
                clock_at(DAY1_START_MS),
                options,
            )
            .await
            .unwrap(),
        );
        assert_eq!(writer.save_status(), WriterSaveStatus::default());
        let path = list_data_files(dir.path()).unwrap()[0].path.clone();
        let mut other = sqlx::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new().filename(path),
        )
        .await
        .unwrap();
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut other)
            .await
            .unwrap();

        let (buffered_tx, buffered_rx) = tokio::sync::oneshot::channel();
        let at = Instant::now();
        let task = tokio::spawn({
            let writer = writer.clone();
            async move {
                let mut row = queued(DAY1_START_MS, day(0), &[Some(1.0)]);
                row.queued_at = at;
                writer
                    .append_queued(row, || buffered_tx.send(()).unwrap())
                    .await
            }
        });
        buffered_rx.await.expect("書き出しで止まる前に呼ばれる");
        for _ in 0..2 {
            let status = writer.save_status();
            assert_eq!(status.unsaved_rows, 1);
            assert_eq!(status.oldest_queued_at, Some(at));
            assert_eq!(writer.save_status_handle().dates(), vec![day(0)]);
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!task.is_finished());

        sqlx::query("COMMIT").execute(&mut other).await.unwrap();
        other.close().await.unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(writer.save_status(), WriterSaveStatus::default());
    }

    /// 上限で捨てる・日付ごとに書けた・最後の書き出しに失敗したときの、状態の数。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_status_follows_the_retained_rows() {
        let dir = TempDir::new("status-retained");
        let writer = TsWriter::open(dir.path(), two_group_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap();
        let handle = writer.save_status_handle();
        writer.set_max_retained_cells(30).await;
        break_inserts(&writer).await;
        let base = Instant::now();
        let at = |i: i64| base + std::time::Duration::from_secs(i as u64);
        for i in 0..11 {
            let mut row = queued(DAY1_START_MS + i * 1_000, day(0), &[Some(1.0), None]);
            row.queued_at = at(i);
            let _ = writer.append_queued(row, || {}).await;
        }
        assert_eq!(
            handle.status(),
            WriterSaveStatus {
                unsaved_rows: 9,
                oldest_queued_at: Some(at(2)),
                dropped_rows: 2,
            }
        );
        writer.close().await.expect_err("最後の書き出しの失敗");
        assert_eq!(
            handle.status(),
            WriterSaveStatus {
                unsaved_rows: 0,
                oldest_queued_at: None,
                dropped_rows: 11,
            }
        );
    }

    /// 外で持っている日付のファイルは、予行でも削除でも残る。離したら消せる。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn held_dates_are_pinned_in_the_plan_and_the_prune() {
        let dir = TempDir::new("held-dates");
        let held = Arc::new(std::sync::Mutex::new(vec![day(0)]));
        TsWriter::open(dir.path(), one_column_config(), clock_at(DAY1_START_MS))
            .await
            .unwrap()
            .close()
            .await
            .unwrap();
        let writer = TsWriter::open(
            dir.path(),
            one_column_config(),
            clock_at(DAY1_START_MS + 3 * DAY_MS),
        )
        .await
        .unwrap()
        .with_held_dates({
            let held = held.clone();
            Arc::new(move || held.lock().unwrap().clone())
        });
        assert_eq!(writer.pinned_dates().await, vec![day(3), day(0)]);
        assert!(writer
            .plan_prune(0, day(3))
            .await
            .unwrap()
            .deleted
            .is_empty());
        assert!(writer
            .prune_files(0, day(3))
            .await
            .unwrap()
            .deleted
            .is_empty());
        held.lock().unwrap().clear();
        assert_eq!(writer.plan_prune(0, day(3)).await.unwrap().deleted.len(), 1);
        assert_eq!(
            writer.prune_files(0, day(3)).await.unwrap().deleted.len(),
            1
        );
        writer.close().await.unwrap();
    }
}
