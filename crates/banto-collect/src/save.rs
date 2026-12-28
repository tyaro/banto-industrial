//! 保存待ちの列と、書き手（[`TsWriter`]）ごとに 1 本の保存の処理
//! （docs/crates/banto-collect-save-queue-design.md §3）。
//!
//! 接続ごとの処理は、読んだ行を [`SaveInput::push`] で列に入れたら次の刻みへ戻る。
//! [`SaveWorker`] が列から 1 行ずつ [`TsWriter::append_queued`] へ渡す。ディスクが止まって
//! いる間も採取は続き、行は列に溜まる。
//!
//! ## ロックの約束
//!
//! - 列のロック（`SaveQueue::state`）は、行を足す・取り出す・日付や数を写す間だけ持つ。
//!   ディスクの操作・`append`・書き手のロックの待ち・`.await` をまたいで持たない。
//! - 順番は「書き手のロック → [`SaveBoard`] → 列 → 書き手の状態の写し」の一方向。書き手の
//!   ロックを持つ側（削除の日付の写し、`on_buffered`）が列のロックを取ることはあるが、列の
//!   ロックを持ったまま書き手のロックを待つことは無い。
//!
//! ## 行はどこにあるか
//!
//! 取り出した行は `in_flight` として列に残し、書き手がバッファへ移し終えた所
//! （`on_buffered`）で除く。どの時点でも、列か書き手のどちらかがその行と日付を持つので、
//! 保持の削除・アーカイブ・日締めの対象から外れる。[`SaveBoard::held_dates`] は、この収集の
//! **すべての**書き手（設定の反映で替わった後、まだ保存を終えていない前の書き手を含む）の
//! 列と未確定の行の日付を返し、書き手を開いた直後に [`TsWriter::with_held_dates`] で登録する。
//! `Collector::writer_handle` から削除を頼む外の呼び手も、これを素通りできない。
//!
//! ## 終わり方
//!
//! 列を閉じると、保存の処理は残った行を全部渡し、書き手を閉じて（最後の書き出し）から
//! 終わる。列が閉じるのは次のどちらか早い方で、二重に閉じても何も起きない。
//!
//! - [`SaveWorker::close`]。その場で閉じ、終わるまで待つ。呼ぶ前に、接続の処理がもう列に
//!   入れないことを呼び手が保証する（止めて join した、または `watch` を差し替えた。接続の
//!   処理は `watch` を借りている間に同期に入れるので、差し替えが返った後に前の列へ入る行は
//!   無い）。
//! - 入れる側（[`SaveInput`]）がいなくなったとき。`SaveInput` は `watch` の値としてだけ
//!   持つので、差し替えたとき、または `Collector` が手放されて接続の処理も全部終わったときに
//!   落ちる。読取りの途中で手放されても、その行が入ってから閉じる。`SaveWorker` の drop では
//!   閉じない（まだ入れる側がいるかもしれない）。
//!
//! ## 記録
//!
//! 書き込みの失敗（`append_failure_*`）はグループごとに始まりと終わりを 1 件ずつ残す
//! （[`AppendHealth`]）。行を捨てたこと（`save_dropped_*`）は書き手ごとに始まりと終わりを
//! 残す。出来事の保存を待つ間も行の保存は進むよう、同じタスクの別の future が順に出す。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;
use std::time::{Duration, Instant};

use banto_tstore::{
    Clock, HeldDates, LocalDate, QueuedRow, TsWriter, TstoreError, WriterStatusHandle,
};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;

use crate::event::{CollectEvent, EventKind, EventSink};

/// 列に溜めてよい量（1 行 = 値の数 + 1）。`banto-tstore` が書けない行を持つときと同じ
/// 数え方（2026-12-28 オーナー決定）。超えたら古い行から捨てる。
pub(crate) const MAX_QUEUED_CELLS: usize = 1_000_000;

/// 1 行を渡す試みの上限。書き手へ移る前に処理が panic した行は、もう 1 回だけ渡す。
const MAX_ATTEMPTS: u8 = 2;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 接続の処理が列に入れる 1 行（1 グループの 1 刻み）。
#[derive(Debug)]
pub(crate) struct SaveRow {
    pub conn_key: String,
    pub group_key: String,
    pub ptime_ms: i64,
    pub values: Vec<Option<f64>>,
}

#[derive(Debug)]
struct Queued {
    row: SaveRow,
    file_date: LocalDate,
    queued_at: Instant,
}

impl Queued {
    fn cells(&self) -> usize {
        self.row.values.len() + 1
    }
}

struct InFlight {
    row: Arc<Queued>,
    attempts: u8,
}

struct QueueState {
    rows: VecDeque<Arc<Queued>>,
    /// 保存の処理が取り出し、まだ書き手のバッファに移っていない行。上限で捨てない。
    in_flight: Option<InFlight>,
    /// `in_flight` を含むセルの数。
    cells: usize,
    /// `in_flight` を含む、日付ごとの行の数。
    dates: BTreeMap<LocalDate, usize>,
    dropped: u64,
    rejected: u64,
    /// 行を捨てている間だけ `Some`。始まる前までの、列と書き手を合わせた捨てた行の累計。
    drop_episode: Option<u64>,
    /// 書き手が捨てた行のうち、すでに見た数。
    writer_dropped_seen: u64,
    closed: bool,
    /// 保存の処理が終わった（以後の行は行き先が無い）。
    finished: bool,
}

impl QueueState {
    fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.in_flight.is_none()
    }

    /// `row` を列の勘定から外す。
    fn forget(&mut self, row: &Queued) {
        self.cells -= row.cells();
        if let Some(count) = self.dates.get_mut(&row.file_date) {
            *count -= 1;
            if *count == 0 {
                self.dates.remove(&row.file_date);
            }
        }
    }

    fn release_in_flight(&mut self) -> bool {
        match self.in_flight.take() {
            Some(in_flight) => {
                self.forget(&in_flight.row);
                true
            }
            None => false,
        }
    }
}

/// 出来事を出す側へ渡すもの。
enum Report {
    /// `true` ならログにも出す。
    Event(CollectEvent, bool),
    End,
}

enum Taken {
    Row(Arc<Queued>),
    Empty,
    Closed,
}

/// 1 つの書き手の保存待ちの列。行を入れるのは [`SaveInput`] だけ。
pub(crate) struct SaveQueue {
    clock: Arc<dyn Clock>,
    writer: WriterStatusHandle,
    max_cells: usize,
    state: Mutex<QueueState>,
    /// 保存の処理を起こす。受け手は 1 つで、`notify_one` は許可を 1 つ残すので、
    /// 「空だった」と「待ち始める」の間に入った行も取りこぼさない。
    wake: Notify,
    /// 列が空になった（[`SaveQueue::wait_empty`]）。
    emptied: Notify,
    reports: mpsc::UnboundedSender<Report>,
}

impl SaveQueue {
    /// 1 行を列に入れる。待つのは列の短いロックだけ。行き先の日付は今の時計で決める。
    fn push(&self, row: SaveRow) {
        let mut evicted = Vec::new();
        let refused = {
            let mut state = lock(&self.state);
            if state.finished {
                state.dropped += 1;
                true
            } else {
                // 日付と入れた順をそろえるため、時計はロックの中で読む（待ちは無い）。
                let queued = Arc::new(Queued {
                    file_date: LocalDate::from_epoch_ms(
                        self.clock.now_ms(),
                        self.clock.utc_offset_ms(),
                    ),
                    queued_at: Instant::now(),
                    row,
                });
                state.cells += queued.cells();
                *state.dates.entry(queued.file_date).or_default() += 1;
                state.rows.push_back(queued);
                while state.cells > self.max_cells && state.rows.len() > 1 {
                    let Some(oldest) = state.rows.pop_front() else {
                        break;
                    };
                    state.forget(&oldest);
                    evicted.push(oldest);
                }
                if !evicted.is_empty() {
                    self.count_dropped(
                        &mut state,
                        evicted.len() as u64,
                        "保存待ちが上限を超えたため、古い行から",
                    );
                }
                false
            }
        };
        self.wake.notify_one();
        if refused {
            // 入れる側がいなくなってから列を閉じるので、通常は来ない。
            eprintln!("banto-collect: 保存の処理が終わった後の 1 行を捨てました");
        }
    }

    /// 列が捨てた行を数え、始まりなら出来事を（出す側へ）積む。
    fn count_dropped(&self, state: &mut QueueState, rows: u64, why: &str) {
        let before = state.dropped + state.writer_dropped_seen;
        state.dropped += rows;
        self.open_drop_episode(state, before, why);
    }

    fn open_drop_episode(&self, state: &mut QueueState, before: u64, why: &str) {
        if state.drop_episode.is_some() {
            return;
        }
        state.drop_episode = Some(before);
        self.report(
            EventKind::SaveDroppedEntered,
            format!("{why}捨て始めました（記録に残りません）"),
        );
    }

    /// 書き手が（自分の上限で）捨てた行があれば、列の分と同じに扱う。
    fn note_writer_drops(&self) {
        let total = self.writer.status().dropped_rows;
        let mut state = lock(&self.state);
        if total > state.writer_dropped_seen {
            let before = state.dropped + state.writer_dropped_seen;
            state.writer_dropped_seen = total;
            self.open_drop_episode(
                &mut state,
                before,
                "書き込めない行が上限を超えたため、古い行から",
            );
        }
    }

    /// 捨てている間だったなら、終わりを残す。
    fn close_drop_episode(&self, state: &mut QueueState, note: &str) {
        if let Some(before) = state.drop_episode.take() {
            let rows = state.dropped + state.writer_dropped_seen - before;
            self.report(
                EventKind::SaveDroppedCleared,
                format!("行を捨てる状態が終わりました（捨てた行 {rows}{note}）"),
            );
        }
    }

    /// 1 行を保存できた。溜まっていた行も無くなっていれば、捨てている間は終わり。
    fn note_saved(&self) {
        let mut state = lock(&self.state);
        if state.is_empty() {
            self.close_drop_episode(&mut state, "");
        }
    }

    /// 出来事を積むだけ（待たない）。保存とログは [`report_loop`] が行う。
    fn report(&self, kind: EventKind, detail: String) {
        let event = CollectEvent::collector(self.clock.now_ms(), kind, detail);
        let _ = self.reports.send(Report::Event(event, true));
    }

    /// 次に保存する行。前の試みが書き手へ移る前に落ちた行が残っていれば、それをもう一度。
    fn take(&self) -> Taken {
        let mut state = lock(&self.state);
        if let Some(in_flight) = state.in_flight.as_mut() {
            if in_flight.attempts < MAX_ATTEMPTS {
                in_flight.attempts += 1;
                return Taken::Row(Arc::clone(&in_flight.row));
            }
            state.release_in_flight();
            self.count_dropped(&mut state, 1, "保存の処理が続けて異常終了したため、行を");
        }
        match state.rows.pop_front() {
            Some(row) => {
                state.in_flight = Some(InFlight {
                    row: Arc::clone(&row),
                    attempts: 1,
                });
                Taken::Row(row)
            }
            None if state.closed => Taken::Closed,
            None => {
                drop(state);
                self.emptied.notify_waiters();
                Taken::Empty
            }
        }
    }

    async fn next(&self) -> Option<Arc<Queued>> {
        loop {
            match self.take() {
                Taken::Row(row) => return Some(row),
                Taken::Closed => return None,
                Taken::Empty => self.wake.notified().await,
            }
        }
    }

    /// 書き手がバッファへ移した（`on_buffered`）。書き手のロックの中から呼ばれる。
    fn buffered(&self) {
        lock(&self.state).release_in_flight();
    }

    /// 書き手が検証で断った行を除く。移し終えていれば何もしない。
    fn reject_in_flight(&self) {
        let mut state = lock(&self.state);
        if state.release_in_flight() {
            state.rejected += 1;
        }
    }

    /// 今ある行が全部書き手へ移るまで待つ。
    async fn wait_empty(&self) {
        loop {
            let emptied = self.emptied.notified();
            tokio::pin!(emptied);
            // 確かめる前に待ち手として登録する（`notify_waiters` は許可を残さない）。
            emptied.as_mut().enable();
            {
                let state = lock(&self.state);
                if state.is_empty() || state.finished {
                    return;
                }
            }
            emptied.await;
        }
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.wake.notify_one();
    }

    /// 列の数と書き手の状態を合わせる。行は「書き手の写しに出る → 列から除く」の順に移る
    /// ので、列のロックの中で両方を読めば行を見落とさない（移る瞬間の 1 行は両方に数える
    /// ことがある）。
    fn status(&self) -> SaveStatus {
        let state = lock(&self.state);
        let writer = self.writer.status();
        let in_flight = state.in_flight.as_ref().map(|f| f.row.queued_at);
        let oldest = in_flight.or_else(|| state.rows.front().map(|row| row.queued_at));
        let queued_rows = state.rows.len() + usize::from(state.in_flight.is_some());
        SaveStatus {
            queued_rows,
            unsaved_rows: queued_rows + writer.unsaved_rows,
            oldest_queued_at: earlier(oldest, writer.oldest_queued_at),
            dropped_rows: state.dropped + writer.dropped_rows,
            rejected_rows: state.rejected,
        }
    }

    fn add_dates(&self, dates: &mut BTreeSet<LocalDate>) {
        // 列 → 書き手の写しの順（[`Self::status`] と同じ理由）。
        let state = lock(&self.state);
        dates.extend(state.dates.keys().copied());
        dates.extend(self.writer.dates());
    }
}

/// 列に行を入れる側の印。最後の `Arc` が落ちると列を閉じる（モジュール doc「終わり方」）。
/// `watch` の値のほかに握ると、手放された `Collector` の保存の処理が終わらなくなる。
pub(crate) struct SaveInput {
    queue: Arc<SaveQueue>,
}

impl SaveInput {
    /// 1 行を列に入れる（[`SaveQueue::push`]）。
    pub fn push(&self, row: SaveRow) {
        self.queue.push(row);
    }
}

impl Drop for SaveInput {
    fn drop(&mut self) {
        self.queue.close();
    }
}

fn earlier(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// 値の保存がどこまで確定したか（[`crate::Collector::save_status`]）。
///
/// 「保存した」と言えるのは、`unsaved_rows` が 0 で、`dropped_rows` と `rejected_rows` が
/// 増えていないときだけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SaveStatus {
    /// 保存待ちの列にある行の数（書き手がまだ受け取っていない）。
    pub queued_rows: usize,
    /// まだ確定していない行の数。列の行と、書き手の中の未確定の行の合計。
    pub unsaved_rows: usize,
    /// その中で最も古い行を列に入れた時刻（単調時計）。無ければ `None`。
    pub oldest_queued_at: Option<Instant>,
    /// 捨てた行の累計。上限を超えて捨てた行（列と書き手）と、最後の書き出しに失敗して
    /// 書けなかった行。設定の反映で替わった前の書き手の分も含む。
    pub dropped_rows: u64,
    /// 書き手が検証で断った行の累計（時計が約 1 日以上飛んだ間の行など）。`append_failure_*`
    /// の出来事にも残る。
    pub rejected_rows: u64,
}

impl SaveStatus {
    /// 最も古い未確定の行が、列に入ってから今までの時間。保存が止まっている間は伸び続ける。
    pub fn oldest_wait(&self) -> Option<Duration> {
        self.oldest_queued_at.map(|at| at.elapsed())
    }

    fn add(&mut self, other: SaveStatus) {
        self.queued_rows += other.queued_rows;
        self.unsaved_rows += other.unsaved_rows;
        self.oldest_queued_at = earlier(self.oldest_queued_at, other.oldest_queued_at);
        self.dropped_rows += other.dropped_rows;
        self.rejected_rows += other.rejected_rows;
    }
}

/// [`SaveStatus`] を、[`crate::Collector`] を借りずに読む口
/// （[`crate::Collector::save_status_handle`]）。書き手のロックを待たない。
#[derive(Clone)]
pub struct SaveStatusHandle {
    board: Arc<SaveBoard>,
}

impl std::fmt::Debug for SaveStatusHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SaveStatusHandle")
            .field(&self.snapshot())
            .finish()
    }
}

impl SaveStatusHandle {
    pub fn snapshot(&self) -> SaveStatus {
        self.board.status()
    }

    /// 書き手を閉じ終えていない保存の処理の数（試験用）。
    #[cfg(test)]
    pub(crate) fn live_savers(&self) -> usize {
        lock(&self.board.state).live.len()
    }
}

#[derive(Default)]
struct BoardState {
    /// 保存を終えていない列。ふだんは 1 つで、設定の反映の間だけ前の書き手の分が加わる。
    live: Vec<Arc<SaveQueue>>,
    /// 終わった書き手が捨てた・断った行の累計。
    retired: SaveStatus,
}

/// 1 つの収集が持つ列の一覧。書き手（`TsWriter`）は握らない。
pub(crate) struct SaveBoard {
    max_cells: usize,
    state: Mutex<BoardState>,
    /// 終わった書き手で失敗が続いたままのグループ。次の書き手が引き継ぎ、最初の成功で
    /// 終わりを残す。
    carried: Mutex<HashMap<String, AppendHealth>>,
}

impl SaveBoard {
    pub fn new(max_cells: usize) -> Arc<Self> {
        Arc::new(Self {
            max_cells,
            state: Mutex::default(),
            carried: Mutex::default(),
        })
    }

    pub fn status_handle(self: &Arc<Self>) -> SaveStatusHandle {
        SaveStatusHandle {
            board: Arc::clone(self),
        }
    }

    pub fn status(&self) -> SaveStatus {
        let state = lock(&self.state);
        let mut total = state.retired;
        for queue in &state.live {
            total.add(queue.status());
        }
        total
    }

    /// [`TsWriter::with_held_dates`] に登録する口。
    pub fn held_dates(self: &Arc<Self>) -> HeldDates {
        let board = Arc::clone(self);
        Arc::new(move || {
            let mut dates = BTreeSet::new();
            for queue in &lock(&board.state).live {
                queue.add_dates(&mut dates);
            }
            dates.into_iter().collect()
        })
    }

    fn retire(&self, queue: &Arc<SaveQueue>) {
        let mut state = lock(&self.state);
        let left = {
            // 閉じた後に入った行があれば（入れる側がいなくなってから閉じるので、通常は
            // 無い）もう書かれないので、`finished` を立てるのと同じロックの中で、捨てた行に
            // 数える。
            let mut queued = lock(&queue.state);
            queued.finished = true;
            let left = queued.rows.len() + usize::from(queued.in_flight.is_some());
            queued.dropped += left as u64;
            queued.rows.clear();
            queued.in_flight = None;
            queued.cells = 0;
            queued.dates.clear();
            left
        };
        if left > 0 {
            eprintln!("banto-collect: 保存の処理が終わるときに残っていた {left} 行を捨てました");
        }
        let last = queue.status();
        state.live.retain(|live| !Arc::ptr_eq(live, queue));
        state.retired.dropped_rows += last.dropped_rows;
        state.retired.rejected_rows += last.rejected_rows;
    }
}

/// 1 つの書き手の保存の処理。[`Self::close`] を呼ばずに手放すと、処理は [`SaveInput`] が
/// 落ちるまで続き、残りを保存して自分で終わる。
pub(crate) struct SaveWorker {
    queue: Arc<SaveQueue>,
    handle: JoinHandle<Result<(), TstoreError>>,
}

impl SaveWorker {
    /// `writer` には [`SaveBoard::held_dates`] を登録しておくこと。返す [`SaveInput`] は、
    /// 接続の処理へ配る `watch` にだけ渡す。
    pub fn start(
        writer: Arc<TsWriter>,
        board: &Arc<SaveBoard>,
        clock: Arc<dyn Clock>,
        events: EventSink,
    ) -> (Self, Arc<SaveInput>) {
        let (reports, report_rx) = mpsc::unbounded_channel();
        let queue = Arc::new(SaveQueue {
            clock,
            writer: writer.save_status_handle(),
            max_cells: board.max_cells.max(1),
            state: Mutex::new(QueueState {
                rows: VecDeque::new(),
                in_flight: None,
                cells: 0,
                dates: BTreeMap::new(),
                dropped: 0,
                rejected: 0,
                drop_episode: None,
                writer_dropped_seen: 0,
                closed: false,
                finished: false,
            }),
            wake: Notify::new(),
            emptied: Notify::new(),
            reports,
        });
        lock(&board.state).live.push(Arc::clone(&queue));
        let saver = Saver {
            writer,
            queue: Arc::clone(&queue),
            board: Arc::clone(board),
            health: HashMap::new(),
        };
        let handle = tokio::spawn(async move {
            let (result, ()) = tokio::join!(saver.run(), report_loop(report_rx, events));
            result
        });
        let input = Arc::new(SaveInput {
            queue: Arc::clone(&queue),
        });
        (Self { queue, handle }, input)
    }

    /// 1 つだけの書き手で動かす（ほかのモジュールの試験用）。
    #[cfg(test)]
    pub fn for_test(
        writer: TsWriter,
        clock: Arc<dyn Clock>,
        events: EventSink,
    ) -> (Self, Arc<SaveInput>) {
        let board = SaveBoard::new(MAX_QUEUED_CELLS);
        let writer = Arc::new(writer.with_held_dates(board.held_dates()));
        Self::start(writer, &board, clock, events)
    }

    /// 今ある行が全部書き手へ移るまで待つ（書き手の中の行は確定していないことがある）。
    pub async fn wait_empty(&self) {
        self.queue.wait_empty().await;
    }

    /// 列を閉じ、残りを保存し、書き手を閉じ終えるまで待つ。エラーは最後の書き出しの失敗。
    pub async fn close(self) -> Result<(), TstoreError> {
        self.queue.close();
        self.handle.await.unwrap_or_else(|err| {
            Err(TstoreError::Storage(format!(
                "保存の処理が異常終了しました: {err}"
            )))
        })
    }
}

/// 積まれた出来事を順に出す。保存の処理と並んで走るので、出来事の保存が待たされても値の
/// 保存は進む。
async fn report_loop(mut reports: mpsc::UnboundedReceiver<Report>, events: EventSink) {
    while let Some(Report::Event(event, log)) = reports.recv().await {
        if log {
            eprintln!(
                "banto-collect: {}",
                event.detail.as_deref().unwrap_or(event.kind.as_str())
            );
        }
        if let Err(panic) = catch_panic(events.emit(event)).await {
            eprintln!("banto-collect: 出来事の記録が異常終了しました: {panic}");
        }
    }
}

/// `future` の panic を `Err`（その文言）にする。panic した future は二度と poll しない。
async fn catch_panic<F: Future>(future: F) -> Result<F::Output, String> {
    let mut future = std::pin::pin!(future);
    std::future::poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(poll) => poll.map(Ok),
            Err(panic) => Poll::Ready(Err(panic
                .downcast_ref::<&str>()
                .map(ToString::to_string)
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "不明な panic".to_string()))),
        },
    )
    .await
}

struct Saver {
    writer: Arc<TsWriter>,
    queue: Arc<SaveQueue>,
    board: Arc<SaveBoard>,
    /// グループごとの、続いている書き込みの失敗。
    health: HashMap<String, AppendHealth>,
}

impl Saver {
    async fn run(mut self) -> Result<(), TstoreError> {
        while let Some(queued) = self.queue.next().await {
            self.save(&queued).await;
        }
        let queue = Arc::clone(&self.queue);
        let result = self.finish().await;
        let _ = queue.reports.send(Report::End);
        result
    }

    async fn save(&mut self, queued: &Queued) {
        let row = &queued.row;
        let append = self.writer.append_queued(
            QueuedRow {
                group_key: &row.group_key,
                ptime_ms: row.ptime_ms,
                values: &row.values,
                file_date: queued.file_date,
                queued_at: queued.queued_at,
            },
            || self.queue.buffered(),
        );
        let failure = match catch_panic(append).await {
            Ok(Ok(())) => None,
            Ok(Err(err)) => {
                self.queue.reject_in_flight();
                Some(err.to_string())
            }
            // 書き手へ移る前なら列に残っていて、`take` がもう一度渡す。移った後なら
            // 書き手のバッファにあり、次の書き出しで書かれる。
            Err(panic) => Some(format!("保存の処理が異常終了しました: {panic}")),
        };
        let saved = failure.is_none();
        self.record(row, failure);
        self.queue.note_writer_drops();
        if saved {
            self.queue.note_saved();
        }
    }

    /// 1 行の結果をグループの失敗の続きに入れ、始まりと終わりだけを出来事にする
    /// （`task.rs` のモジュール doc「H4」）。失敗は毎回ログに出す。
    fn record(&mut self, row: &SaveRow, failure: Option<String>) {
        let health = match self.health.get_mut(&row.group_key) {
            Some(health) => health,
            None => self.health.entry(row.group_key.clone()).or_default(),
        };
        if !health.failing {
            if let Some(carried) = lock(&self.board.carried).remove(&row.group_key) {
                *health = carried;
            }
        }
        // `record` first (its own `streak` counter is the single source of
        // truth), then the eprintln below reads the just-updated `streak`.
        let transition = health.record(failure.is_none());
        if let Some(reason) = &failure {
            eprintln!(
                "banto-collect: 接続 {} グループ {} の書き込みに失敗しました \
                 (ptime={}, 連続{}回目): {reason}",
                row.conn_key, row.group_key, row.ptime_ms, health.streak
            );
        }
        let (kind, detail) = match transition {
            Some(AppendTransition::Entered { .. }) => (
                EventKind::AppendFailureEntered,
                format!(
                    "グループ {} の書き込みが失敗し始めました: {}",
                    row.group_key,
                    failure.as_deref().unwrap_or("不明なエラー")
                ),
            ),
            Some(AppendTransition::Recovered { streak }) => (
                EventKind::AppendFailureCleared,
                format!(
                    "グループ {} の書き込みが{streak}回の失敗から復旧しました",
                    row.group_key
                ),
            ),
            None => return,
        };
        let event =
            CollectEvent::connection(row.ptime_ms, kind, row.conn_key.clone(), Some(detail));
        let _ = self.queue.reports.send(Report::Event(event, false));
    }

    /// 書き手を閉じる（最後の書き出し）。書けなかった行の数と理由を残す。
    async fn finish(self) -> Result<(), TstoreError> {
        let Self {
            writer,
            queue,
            board,
            health,
        } = self;
        let before = queue.writer.status().dropped_rows;
        let result = match catch_panic(retire_writer(writer)).await {
            Ok(result) => result,
            Err(panic) => Err(TstoreError::Storage(format!(
                "書き手を閉じる処理が異常終了しました: {panic}"
            ))),
        };
        // 書き手を閉じられず（ほかに握る者がいて）書き出しだけ試みたときの失敗では、行は
        // 書き手に残ったままで、もう書かれない。
        let last = queue.writer.status();
        let lost = last.dropped_rows - before + last.unsaved_rows as u64;
        {
            let mut state = lock(&queue.state);
            let mut note = String::new();
            if lost > 0 {
                let reason = result
                    .as_ref()
                    .err()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "不明なエラー".to_string());
                let total_before = state.dropped + state.writer_dropped_seen;
                state.writer_dropped_seen = last.dropped_rows;
                state.dropped += last.unsaved_rows as u64;
                queue.open_drop_episode(
                    &mut state,
                    total_before,
                    "最後の書き出しに失敗したため、書けなかった行を",
                );
                note = format!("。うち最後の書き出しの失敗で {lost}: {reason}");
            }
            queue.close_drop_episode(&mut state, &note);
        }
        lock(&board.carried).extend(health.into_iter().filter(|(_, h)| h.failing));
        board.retire(&queue);
        queue.emptied.notify_waiters();
        result
    }
}

/// Retire one writer `Arc`: close (final flush + pool shutdown) if we hold
/// the sole reference, otherwise fall back to a bare flush. Someone else can
/// hold a clone for a moment (a retention prune through
/// `Collector::writer_handle`), so failing to unwrap is an expected occasional
/// outcome, not a bug. Either branch writes every buffered row, which is the
/// invariant that matters - which branch runs is secondary.
async fn retire_writer(writer: Arc<TsWriter>) -> Result<(), TstoreError> {
    match Arc::try_unwrap(writer) {
        Ok(writer) => writer.close().await,
        Err(still_shared) => still_shared.flush().await,
    }
}

/// The transition [`AppendHealth::record`] reports - `None` on every
/// non-edge call (a repeat failure within an already-reported streak, or a
/// success while already healthy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppendTransition {
    /// The first failure of a new streak (`streak` is always 1 here).
    Entered { streak: u64 },
    /// A success ended a streak of `streak` (>= 1) consecutive failures.
    Recovered { streak: u64 },
}

/// One group's append failure-streak tracker (H4, `task.rs`'s module doc) - a
/// pure edge detector that [`Saver::record`] drives. Kept per group (not per
/// connection): the `UnknownGroup` failure mode can affect one group on a
/// connection while its siblings keep succeeding, so a single connection-wide
/// flag could flap between "recovered" and "entered" from unrelated groups'
/// successes/failures within the very same tick.
#[derive(Debug, Default, Clone, Copy)]
struct AppendHealth {
    failing: bool,
    streak: u64,
}

impl AppendHealth {
    /// Record one append outcome. `succeeded = false` increments the streak
    /// and reports `Entered` the moment it starts (streak 0 -> 1);
    /// `succeeded = true` reports `Recovered` (with the streak length that
    /// just ended) iff a streak was in progress, then resets it to 0.
    fn record(&mut self, succeeded: bool) -> Option<AppendTransition> {
        if succeeded {
            if self.failing {
                let streak = self.streak;
                self.failing = false;
                self.streak = 0;
                Some(AppendTransition::Recovered { streak })
            } else {
                None
            }
        } else {
            self.streak += 1;
            if self.failing {
                None
            } else {
                self.failing = true;
                Some(AppendTransition::Entered {
                    streak: self.streak,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
