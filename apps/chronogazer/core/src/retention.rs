//! 保持期間（`retention.days`）で古い時系列データファイルを消す（#538）。
//!
//! 以前は設定値（[`crate::settings::StoreSettings::retention_days`]）を持つ
//! だけで、どこも削除を行わなかった（`collect` のモジュール doc に「別途実装
//! する」とあった）ため、データファイルは増え続けていつかディスクを埋めた。
//! ここがその実装で、`banto-hub` の `runtime::prune_once` と同じ考え方に揃える。
//!
//! # いつ消すか
//!
//! * **起動時に 1 回**、その後は**ローカル日付が変わったとき 1 回**。判定は
//!   [`needs_sweep`]（純関数）。時計は [`CHECK_INTERVAL`] ごとに見るだけで、
//!   24 時間タイマーにはしない（夏時間や時計の補正で「日付が変わった」と
//!   「24 時間たった」がずれても、ファイル名の日付基準の削除と食い違わない）。
//! * 保持日数は**掃除のたびに設定から読み直す**ので、設定を変えたら次の掃除
//!   （次の日付の変わり目、または再起動）から効く。変更の保存では消さない
//!   （保存で不可逆な削除を起こさない。banto-hub と同じ約束）。
//! * 削除は [`Pruner`]（本番は [`pruner_for`] = [`crate::archive::prune::prune_archived`] →
//!   [`CollectorService::prune_data_files_checked`]）を通す。収集が走っていれば**書き手（`TsWriter`）のロックの下で**消し、
//!   書き手が今開いている日付のファイルは古くても消さない（flush の失敗で
//!   日付の切り替えができず、古い日付のファイルと未書き込みの行を抱えたままの
//!   間に、保持日数が小さい設定で消すと行き先が無くなる。#538 レビュー）。
//!   `data.dir` は収集と同じディレクトリ（起動時に解決した値）で、実行中に
//!   設定を変えても再起動まで反映されない。
//!
//! # 何を消さないか
//!
//! * **本番では消さずに退避へ移す**（#1306 ⑤b、オーナー決定 2026-12-08。
//!   [`crate::archive::prune::ARCHIVE_PRUNE_ENABLED`] は true）。保持の削除は条件を満たした
//!   SQLite を、`-wal` を書き戻した本体 1 つだけで `<data.dir>/archive-evacuated`
//!   （[`crate::archive::prune::EVACUATED_DIR`]）へ、退避した時刻を入れた名前
//!   `<元の名前>.evacuated-<epoch ms>` で移し、その時刻から 30 日
//!   （[`crate::archive::prune::EVACUATED_KEEP_MS`]）を過ぎたら同じ巡回で退避からも消す。復旧の手順は `apps/chronogazer/README.md`。
//! * **2 段目に書き出していない日は消さない（移さない）**（#1306 段 3 の ②、2026-12-06）。
//!   保持期間を過ぎても、2 段目の完了の印が今の元と一致し、印の `written_at_ms` から 24 時間
//!   たち、削除の巡回で読み直して有効なときだけ移す。版の数を持たない古い元（`noid`）は移さずに
//!   残す。残した件数は理由ごとにログに出す（[`crate::archive::prune`]）。
//! * 保持期間の判定は [`banto_tstore::prune_files`] と同じ。ファイル名の日付だけで決め、
//!   **今日の日付のファイルは `retention.days` に関わらず残す**。書き込み中の
//!   ファイルは今日のファイル（日付の変わり目の直後、書き込み側がまだ
//!   切り替えていない前日のファイルも、保持日数は 1 以上なので残る）。
//! * 保持日数が無制限（`None`）・0 以下・`u32` に収まらないときは**削除側では
//!   なく保持側に倒す**（掃除そのものを飛ばす。[`plan_sweep`]）。
//! * **設定を読めなかったとき**（DB のロック・I/O エラー）も同じく消さない。
//!   「未設定 = 既定の 90 日」と「読めなかった」は別で、後者で既定値に
//!   倒すと、利用者が長い保持期間（例 365 日）を設定していても 90 日で消して
//!   しまう。その掃除は飛ばし、**日付を記録せずに**次の確認（
//!   [`CHECK_INTERVAL`] 後）でやり直す。
//! * データファイルの名前の形（`YYYYMMDD-NNN.sqlite3`）でないものには触らない。
//!
//! # 失敗しても収集を止めない
//!
//! 掃除の失敗（設定を読めない、削除に失敗した）はログに出すだけで、収集にも
//! 次の掃除にも影響しない。削除は同期の `std::fs` なので `spawn_blocking` で
//! 回し、ランタイムを塞がない。
//!
//! 結果は標準エラー出力のログに残す（banto-hub も監査やイベントには残さず
//! ログだけ。ChronoGazer の `collect_events` は収集の出来事用なので使わない）。
//!
//! # 止め方（abort しない。2026-10-13）
//!
//! 常駐ループは [`RetentionTask`] の**止める合図**（`tokio::sync::watch`）で
//! 止め、`JoinHandle::abort()` では止めない。[`RetentionTask::stop`] は合図を
//! 送ってから**ループの終わりを待つ**。合図が効くのは掃除と掃除の間（次の確認
//! までの待ち）だけで、**掃除（設定の読み取りと削除）の途中なら、その掃除を
//! 最後まで終えてから止まる**。合図の `Sender` が drop されたとき（持ち主の
//! [`RetentionTask`] がいなくなった）も「止める」として扱う。
//!
//! [`RetentionTask::stop`] は `&self` で、`JoinHandle` を**終わりが実際に
//! 取れるまで手放さない**（PR #597 のレビュー）。呼び出し側の時間切れ
//! （`tokio::time::timeout`）で `stop()` の future が落ちても handle は
//! [`RetentionTask`] の中に残るので、もう一度 `stop()` を呼べば、まだ走って
//! いる掃除の終わりを改めて待つ。handle を取り出して await する形だと、時間
//! 切れで handle ごと落ちてタスクが切り離され、次の `stop()` は掃除の途中でも
//! すぐ「止まった」と返してしまう。
//!
//! エンジンは掃除のタスクに **A1 の排他（の `Arc`）を持たせる**
//! （[`spawn_holding`]）。終了が時間切れで返ってエンジンが drop されても、
//! 掃除が終わるまで排他は返らないので、別のプロセスが同じ DB を開いて
//! いる間に裏でこの掃除が DB に触れることはない（PR #597 のレビュー）。
//!
//! abort しない理由: 掃除は最初に [`store_config`] で設定 DB を読み、その
//! `pool.acquire()` は新しい接続を開くことが多い。sqlx（sqlite）の接続の確立は
//! 別の OS スレッドで進むので、確立の途中で future を落とすと、そのスレッドは
//! 呼び出し側がいなくなっても DB を開いたまま続き、**pool の勘定の外で**自分で
//! 閉じる。`Pool::close()` はこの接続を待たないので、終了（エンジンの
//! `shutdown` の pool を閉じる手順）が返った**後で** `sqlite3_close` が WAL を
//! 本体へ書き戻し `-wal`/`-shm` を消す。`startup_recovery` のテストで、終了の
//! 直後にゴミで上書きした DB の先頭が `SQLite format 3` に戻っていた（負荷時
//! だけ。終了の後 7〜720 ms DB のファイルが開いたままだった）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use banto_tstore::{Clock, LocalDate, SystemClock};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::collect::CollectorService;
use crate::settings::{store_config, SettingsService};

/// 削除の実行役: `(保持日数, 今日)` を受けて、消したファイルの数（失敗は文言）
/// を返す。本番は [`pruner_for`]。テストは差し替えられる。
pub type Pruner = Arc<
    dyn Fn(u32, LocalDate) -> Pin<Box<dyn Future<Output = Result<usize, String>> + Send>>
        + Send
        + Sync,
>;

/// 収集サービス経由の [`Pruner`]。判定つきの削除（2 段目に書き出して 24 時間たち、読み直して有効な
/// 日だけを消す。[`crate::archive::prune::prune_archived`]、#1306 段 3 の ②）は、2 段目の読み出しへの
/// 配線まで**本番では無効**で、何も消さない（[`crate::archive::prune::ARCHIVE_PRUNE_ENABLED`]。
/// オーナーのレビュー #1442）。印の経過時間は `clock` の今で測る。
pub fn pruner_for(collect: CollectorService, clock: Arc<dyn Clock>) -> Pruner {
    Arc::new(move |days, today| {
        let (collect, clock) = (collect.clone(), Arc::clone(&clock));
        Box::pin(async move {
            crate::archive::prune::prune_for_production(&collect, days, today, clock.now_ms())
                .await
                .map(|report| report.deleted.len())
        })
    })
}

/// 日付が変わったかを見る間隔。掃除そのものは日に 1 回だが、見るのは
/// これより細かく（変わり目から最長でこの間隔だけ遅れる）。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// 保持日数の設定から、この掃除でやることを決める。**判断はここだけ**
/// （純関数。状態の総当たりを表でテストする）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepPlan {
    /// 無制限（利用者が「消さない」を選んだ）。
    Unlimited,
    /// 想定外の値（0 以下、または `u32` に収まらない）。DB を直接編集された
    /// 等でしか入らない。**消さずに**ログに出す。
    Invalid(i64),
    /// この日数より古いファイルを消す（1 以上）。
    Prune(u32),
}

/// 設定値（[`crate::settings::StoreSettings::retention_days`]）→ [`SweepPlan`]。
pub fn plan_sweep(retention_days: Option<i64>) -> SweepPlan {
    match retention_days {
        None => SweepPlan::Unlimited,
        Some(days) if days <= 0 => SweepPlan::Invalid(days),
        Some(days) => match u32::try_from(days) {
            Ok(days) => SweepPlan::Prune(days),
            Err(_) => SweepPlan::Invalid(days),
        },
    }
}

/// 掃除を始めるか。前回掃除した日付が**今日と違う**（まだ掃除していない、
/// または日付が変わった）とき。時計が戻って日付が前に動いたときも「違う」
/// ので掃除する（空振りで害は無い）。
pub fn needs_sweep(last_swept: Option<LocalDate>, today: LocalDate) -> bool {
    last_swept != Some(today)
}

/// 1 回の掃除の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepOutcome {
    /// 無制限なので何もしなかった。
    SkippedUnlimited,
    /// 保持日数が想定外の値なので何もしなかった。
    SkippedInvalid(i64),
    /// 削除した（0 件も含む）。
    Pruned { days: u32, deleted: usize },
    /// 削除に失敗した（一部は消えているかもしれない）。
    Failed(String),
    /// 保持設定を**読めなかった**ので何もしなかった。次の確認でやり直す
    /// （既定値に倒して消すことはしない）。
    SettingsUnreadable(String),
}

/// 掃除を 1 回行う。保持日数は `settings` から**今**読む。読めなければ
/// **何も消さず** [`SweepOutcome::SettingsUnreadable`] を返す（未設定は既定値
/// だが、読み取りの失敗は既定値ではない）。`today` は `clock` のローカル日付。
pub async fn sweep_once(
    settings: &SettingsService,
    prune: &Pruner,
    clock: &dyn Clock,
) -> SweepOutcome {
    let retention_days = match store_config(settings).await {
        Ok(config) => config.retention_days,
        Err(err) => {
            let outcome = SweepOutcome::SettingsUnreadable(err.to_string());
            log_outcome(&outcome);
            return outcome;
        }
    };
    let today = LocalDate::from_epoch_ms(clock.now_ms(), clock.utc_offset_ms());
    let outcome = match plan_sweep(retention_days) {
        SweepPlan::Unlimited => SweepOutcome::SkippedUnlimited,
        SweepPlan::Invalid(days) => SweepOutcome::SkippedInvalid(days),
        SweepPlan::Prune(days) => match prune(days, today).await {
            Ok(deleted) => SweepOutcome::Pruned { days, deleted },
            Err(err) => SweepOutcome::Failed(err),
        },
    };
    log_outcome(&outcome);
    outcome
}

fn log_outcome(outcome: &SweepOutcome) {
    match outcome {
        SweepOutcome::SkippedUnlimited => {
            eprintln!("banto: 時系列データの保持期間は無制限のため、古いファイルの削除を飛ばしました")
        }
        SweepOutcome::SkippedInvalid(days) => eprintln!(
            "banto: 時系列データの保持日数の値が想定外のため、古いファイルの削除を飛ばしました: {days}"
        ),
        SweepOutcome::Pruned { days, deleted } if *deleted > 0 => eprintln!(
            "banto: 時系列データの保持期間（{days} 日）を過ぎたファイルを {deleted} 件削除しました"
        ),
        SweepOutcome::Pruned { .. } => {}
        SweepOutcome::Failed(err) => {
            eprintln!("banto: 時系列データの古いファイルの削除に失敗しました: {err}")
        }
        SweepOutcome::SettingsUnreadable(err) => eprintln!(
            "banto: 保持設定を読めなかったため、古いファイルの削除を飛ばしました（次の確認でやり直します）: {err}"
        ),
    }
}

/// この結果で「今日の掃除は済んだ」と記録してよいか。設定を読めなかった
/// 掃除だけは済んでいない（何も判断できていない）ので、やり直す。
fn sweep_is_done(outcome: &SweepOutcome) -> bool {
    !matches!(outcome, SweepOutcome::SettingsUnreadable(_))
}

/// 起動時 + 日付が変わるたびに掃除し続ける（`stop` の合図が立つか、その
/// `Sender` が drop されるまで。止め方はモジュール doc「止め方」）。呼び出し側が
/// spawn する（`src-tauri` は新規依存を持たない規約なので、`tokio::spawn`
/// ではなく future を返す形にして、ランタイムは呼ぶ側が選ぶ）。
pub async fn run(
    settings: SettingsService,
    collect: CollectorService,
    stop: watch::Receiver<bool>,
) {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    run_with(
        settings,
        pruner_for(collect, Arc::clone(&clock)),
        clock,
        CHECK_INTERVAL,
        stop,
    )
    .await
}

/// [`run`] の削除役・時計・間隔を差し替えられる版（テスト用に公開）。
///
/// 1 周は「合図が立っていれば抜ける → 必要なら掃除を**最後まで**行う（掃除は
/// 合図と競わせない = 途中で止めない）→ `interval` か合図（または `Sender` の
/// drop）のどちらか早い方まで待つ」。
pub async fn run_with(
    settings: SettingsService,
    prune: Pruner,
    clock: Arc<dyn Clock>,
    interval: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let mut last_swept: Option<LocalDate> = None;
    loop {
        // `has_changed()` が `Err` = `Sender` が drop された（持ち主がいなくなった）。
        // 値だけを見ると、合図を送らずに drop されたとき（タスクの最初の poll
        // より前・待ちの `sleep` が勝った直後）は `false` のままで、持ち主が
        // 消えた後に掃除を 1 回まるごと走らせてしまう（PR #597 のレビュー）。
        if stop.has_changed().is_err() || *stop.borrow_and_update() {
            return;
        }
        let today = LocalDate::from_epoch_ms(clock.now_ms(), clock.utc_offset_ms());
        if needs_sweep(last_swept, today) {
            // 掃除は合図と競わせない（`select!` に入れない）。DB の読み取りと
            // 削除の途中で止めると、sqlx の接続が pool の外に残る（モジュール doc）。
            let outcome = sweep_once(&settings, &prune, clock.as_ref()).await;
            // 設定を読めなかったときは日付を記録せず、次の確認でやり直す。
            // それ以外は失敗しても同じ日に掃除し直さない（毎分のログ溢れを避ける）。
            // 次の日付の変わり目か再起動で、もう一度試す。
            if sweep_is_done(&outcome) {
                last_swept = Some(today);
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            changed = stop.changed() => {
                // `Err` = `Sender` が drop された（持ち主がいなくなった）。
                // これも止める。`Ok` なら次の周の先頭で値を見る。
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

/// spawn 済みの常駐ループ（[`spawn_holding`]）と、その止める合図。止めるのは
/// [`RetentionTask::stop`]（abort しない。モジュール doc「止め方」）。drop すると
/// 合図の `Sender` が落ちるので、ループは（掃除の途中ならそれを終えてから）
/// 止まるが、終わりは待たない。
pub struct RetentionTask {
    stop: watch::Sender<bool>,
    /// ループの `JoinHandle`。終わりを取れたら `None` にする。`stop()` の
    /// future が途中で落ちても残る（モジュール doc「止め方」）。
    handle: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl RetentionTask {
    /// 止める合図を受ける future を作って、今のランタイムに spawn する。
    pub(crate) fn spawn_with<F, Fut>(make: F) -> Self
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let (stop, receiver) = watch::channel(false);
        Self {
            stop,
            handle: tokio::sync::Mutex::new(Some(tokio::spawn(make(receiver)))),
        }
    }

    /// 止める合図だけを送る（待たない）。何度呼んでもよい。終わりを待つのは
    /// [`RetentionTask::stop`]。
    pub fn request_stop(&self) {
        self.stop.send_replace(true);
    }

    /// 止める合図を送り、ループの終わりを待つ。掃除の途中なら、その掃除が
    /// 最後まで終わってから返る。何度呼んでもよく、**途中で落とされても**
    /// （時間切れ）handle は手放さないので、次の呼び出しがまた終わりを待つ。
    /// 終わりを一度取れた後は、すぐ返る。
    pub async fn stop(&self) {
        self.request_stop();
        let mut slot = self.handle.lock().await;
        let Some(handle) = slot.as_mut() else {
            return;
        };
        // `&mut JoinHandle` を待つ: ここで落とされても handle は `slot` に残る。
        let result = handle.await;
        *slot = None;
        if let Err(err) = result {
            if err.is_panic() {
                eprintln!("banto: 保持期間の掃除のタスクが異常終了していました: {err}");
            }
        }
    }
}

/// 常駐ループ（エンジンからは [`run`]）を今のランタイムに spawn し、`hold` を
/// **ループが終わるまで**タスクに持たせる。エンジンは A1 の排他（の `Arc`）を
/// 渡す: 終了が時間切れで返り、エンジンが drop された後も、掃除が DB に
/// 触れている間は排他を返さない（モジュール doc「止め方」、PR #597 のレビュー）。
pub(crate) fn spawn_holding<H, F, Fut>(hold: H, make: F) -> RetentionTask
where
    H: Send + 'static,
    F: FnOnce(watch::Receiver<bool>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    RetentionTask::spawn_with(move |stop| {
        let looping = make(stop);
        async move {
            let _hold = hold;
            looping.await
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{migrate_memory, Db};
    use crate::settings::{set_store_config, StoreSettings};
    use crate::test_support::TempDir;
    use banto_tstore::ManualClock;
    use std::path::{Path, PathBuf};

    const OFFSET_MS: i64 = 9 * 3_600_000;
    /// 2026-07-12T00:00:00Z（= 日本時間 09:00）。
    const DAY1_MS: i64 = 20_646 * 86_400_000;
    const DAY_MS: i64 = 86_400_000;

    fn date(offset_days: i64) -> LocalDate {
        LocalDate::from_epoch_ms(DAY1_MS + offset_days * DAY_MS, OFFSET_MS)
    }

    fn touch(dir: &TempDir, d: LocalDate) -> PathBuf {
        let path = dir.path().join(format!("{}-001.sqlite3", d.to_yyyymmdd()));
        std::fs::write(&path, b"").expect("touch");
        path
    }

    /// ディレクトリを直接 `prune_files` する削除役（書き手なしのテスト用）。
    fn dir_pruner(path: &Path) -> Pruner {
        let path = path.to_path_buf();
        Arc::new(move |days, today| {
            let path = path.clone();
            Box::pin(async move {
                banto_tstore::prune_files(&path, days, today)
                    .map(|report| report.deleted.len())
                    .map_err(|err| err.to_string())
            })
        })
    }

    async fn settings_with(retention_days: Option<i64>) -> SettingsService {
        let pool = migrate_memory().await.expect("migrate_memory");
        let svc = SettingsService::new(Db::Sqlite(pool));
        set_store_config(
            &svc,
            &StoreSettings {
                data_dir: "./data".to_string(),
                retention_days,
            },
        )
        .await
        .unwrap();
        svc
    }

    /// 設定を読めない（DB が使えない）ときは、既定の 90 日に倒さず何も消さない。
    /// 設定が 365 日でも 90 日で消してしまうことを防ぐ。
    #[tokio::test]
    async fn an_unreadable_setting_deletes_nothing_instead_of_falling_back_to_default() {
        let dir = TempDir::new();
        let ancient = touch(&dir, date(-1000));
        let pool = migrate_memory().await.expect("migrate_memory");
        let svc = SettingsService::new(Db::Sqlite(pool.clone()));
        pool.close().await; // 以後の読み取りはすべて失敗する
        let clock = ManualClock::new(DAY1_MS, OFFSET_MS);
        let outcome = sweep_once(&svc, &dir_pruner(dir.path()), &clock).await;
        assert!(
            matches!(outcome, SweepOutcome::SettingsUnreadable(_)),
            "{outcome:?}"
        );
        assert!(ancient.exists(), "読めなかったら消さない");
    }

    /// 設定を読めなかった掃除は「その日は済んだ」と記録しない（次の確認で
    /// やり直す）。それ以外の結果は記録する。
    #[test]
    fn only_an_unreadable_setting_is_retried_within_the_same_day() {
        assert!(!sweep_is_done(&SweepOutcome::SettingsUnreadable(
            "x".into()
        )));
        assert!(sweep_is_done(&SweepOutcome::SkippedUnlimited));
        assert!(sweep_is_done(&SweepOutcome::SkippedInvalid(0)));
        assert!(sweep_is_done(&SweepOutcome::Pruned {
            days: 1,
            deleted: 0
        }));
        assert!(sweep_is_done(&SweepOutcome::Failed("x".into())));
    }

    /// 収集が走っていないときは、サービス経由でもそのまま消せる。
    #[tokio::test]
    async fn the_service_prunes_when_collection_is_not_running() {
        let dir = TempDir::new();
        let old = touch(&dir, date(0));
        let today_file = touch(&dir, date(100));
        let pool = migrate_memory().await.expect("migrate_memory");
        let collect = CollectorService::new(
            pool,
            dir.path().to_path_buf(),
            crate::test_support::drivers(),
        );
        let report = collect
            .prune_data_files_checked(7, date(100), |_| async { true })
            .await
            .unwrap();
        assert_eq!(report.deleted, vec![old.clone()]);
        assert!(!old.exists());
        assert!(today_file.exists());
    }

    #[test]
    fn plan_sweep_table() {
        assert_eq!(plan_sweep(None), SweepPlan::Unlimited);
        assert_eq!(plan_sweep(Some(0)), SweepPlan::Invalid(0));
        assert_eq!(plan_sweep(Some(-5)), SweepPlan::Invalid(-5));
        assert_eq!(plan_sweep(Some(1)), SweepPlan::Prune(1));
        assert_eq!(plan_sweep(Some(90)), SweepPlan::Prune(90));
        assert_eq!(
            plan_sweep(Some(u32::MAX as i64)),
            SweepPlan::Prune(u32::MAX)
        );
        let too_big = u32::MAX as i64 + 1;
        assert_eq!(plan_sweep(Some(too_big)), SweepPlan::Invalid(too_big));
    }

    /// 日付が変わったときだけ掃除する（起動直後 = 前回なし も掃除する）。
    #[test]
    fn needs_sweep_fires_on_startup_and_on_date_change_only() {
        let d1 = date(0);
        let d2 = date(1);
        assert!(needs_sweep(None, d1), "起動時");
        assert!(!needs_sweep(Some(d1), d1), "同じ日は 2 度やらない");
        assert!(needs_sweep(Some(d1), d2), "日付が変わった");
        assert!(needs_sweep(Some(d2), d1), "時計が戻っても掃除し直す");
    }

    /// 保持日数より古いファイルが消え、今日のファイルと範囲内のファイルは
    /// 残る。データファイルの形でないものには触らない。
    #[tokio::test]
    async fn sweep_deletes_old_files_but_keeps_today_and_strangers() {
        let dir = TempDir::new();
        let today = date(100);
        let old = touch(&dir, date(100 - 91));
        let edge = touch(&dir, date(100 - 90));
        let yesterday = touch(&dir, date(99));
        let today_file = touch(&dir, today);
        let stranger = dir.path().join("notes.txt");
        std::fs::write(&stranger, b"x").unwrap();

        let svc = settings_with(Some(90)).await;
        let clock = ManualClock::new(DAY1_MS + 100 * DAY_MS, OFFSET_MS);
        let outcome = sweep_once(&svc, &dir_pruner(dir.path()), &clock).await;

        assert_eq!(
            outcome,
            SweepOutcome::Pruned {
                days: 90,
                deleted: 1
            }
        );
        assert!(!old.exists(), "91 日前は消える");
        assert!(edge.exists(), "ちょうど 90 日前は残る");
        assert!(yesterday.exists());
        assert!(today_file.exists(), "今日のファイルは残る");
        assert!(stranger.exists(), "データファイルでないものは触らない");
    }

    /// 保持日数 1 でも今日と昨日（日付の変わり目に書き込み側が切り替え前の
    /// ファイル）は残る。
    #[tokio::test]
    async fn sweep_with_one_day_keeps_today_and_yesterday() {
        let dir = TempDir::new();
        let two_ago = touch(&dir, date(98));
        let yesterday = touch(&dir, date(99));
        let today_file = touch(&dir, date(100));
        let svc = settings_with(Some(1)).await;
        let clock = ManualClock::new(DAY1_MS + 100 * DAY_MS, OFFSET_MS);
        sweep_once(&svc, &dir_pruner(dir.path()), &clock).await;
        assert!(!two_ago.exists());
        assert!(yesterday.exists());
        assert!(today_file.exists());
    }

    /// 無制限・想定外の値では 1 つも消さない。
    #[tokio::test]
    async fn sweep_unlimited_deletes_nothing() {
        let dir = TempDir::new();
        let ancient = touch(&dir, date(-1000));
        let svc = settings_with(None).await;
        let clock = ManualClock::new(DAY1_MS, OFFSET_MS);
        assert_eq!(
            sweep_once(&svc, &dir_pruner(dir.path()), &clock).await,
            SweepOutcome::SkippedUnlimited
        );
        assert!(ancient.exists());
    }

    /// データディレクトリがまだ無い（まだ何も書いていない）のは失敗ではない。
    #[tokio::test]
    async fn sweep_with_missing_data_dir_is_not_a_failure() {
        let dir = TempDir::new();
        let svc = settings_with(Some(90)).await;
        let clock = ManualClock::new(DAY1_MS, OFFSET_MS);
        let outcome = sweep_once(&svc, &dir_pruner(&dir.path().join("nope")), &clock).await;
        assert_eq!(
            outcome,
            SweepOutcome::Pruned {
                days: 90,
                deleted: 0
            }
        );
    }

    /// 設定を変えたら次の掃除から効く: 90 日では残った 30 日前のファイルが、
    /// 7 日に変えたあとの掃除で消える。
    #[tokio::test]
    async fn a_changed_setting_takes_effect_on_the_next_sweep() {
        let dir = TempDir::new();
        let thirty_ago = touch(&dir, date(70));
        let svc = settings_with(Some(90)).await;
        let clock = ManualClock::new(DAY1_MS + 100 * DAY_MS, OFFSET_MS);

        sweep_once(&svc, &dir_pruner(dir.path()), &clock).await;
        assert!(thirty_ago.exists(), "90 日設定では残る");

        set_store_config(
            &svc,
            &StoreSettings {
                data_dir: "./data".to_string(),
                retention_days: Some(7),
            },
        )
        .await
        .unwrap();
        assert!(thirty_ago.exists(), "設定の保存だけでは消さない");

        sweep_once(&svc, &dir_pruner(dir.path()), &clock).await;
        assert!(!thirty_ago.exists(), "次の掃除で 7 日設定が効く");
    }

    /// 常駐ループ: 起動時に掃除し、日付が変わるまで再掃除せず、変わったら
    /// 掃除する。時間は止めず、間隔を短くして実時間で回す（`start_paused`
    /// だと SQLite プールの待ち時間まで進んでしまう）。
    #[tokio::test]
    async fn run_sweeps_at_startup_and_again_only_after_the_date_changes() {
        let dir = TempDir::new();
        let day0 = touch(&dir, date(0));
        let svc = settings_with(Some(7)).await;
        let clock = Arc::new(ManualClock::new(DAY1_MS + 100 * DAY_MS, OFFSET_MS));
        let task = {
            let (svc, prune, clock) = (svc.clone(), dir_pruner(dir.path()), clock.clone());
            RetentionTask::spawn_with(move |stop| {
                run_with(svc, prune, clock, Duration::from_millis(20), stop)
            })
        };

        async fn wait_until_gone(path: &Path) {
            for _ in 0..200 {
                if !path.exists() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        wait_until_gone(&day0).await;
        assert!(!day0.exists(), "起動時に古いファイルが消える");

        // 同じ日のうちに古いファイルが現れても、再掃除はしない。
        let day1 = touch(&dir, date(1));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(day1.exists(), "同じ日は 2 回目の掃除をしない");

        // 日付が変わると掃除する。
        clock.set_now_ms(DAY1_MS + 101 * DAY_MS);
        wait_until_gone(&day1).await;
        assert!(!day1.exists(), "日付が変わったら掃除する");
        tokio::time::timeout(Duration::from_secs(10), task.stop())
            .await
            .expect("止める合図で止まる");
    }

    /// 待ちの上限（`interval` が長くても止まるまでの時間の上限）。負荷の高い CI
    /// でも落ちない程度に大きく、`LONG_INTERVAL` よりは十分に小さく。
    const STOP_DEADLINE: Duration = Duration::from_secs(5);
    /// 「次の確認まで待っている間」を作るための長い間隔。
    const LONG_INTERVAL: Duration = Duration::from_secs(3600);

    /// 削除役の future が最後まで走らずに drop されたら `cancelled` を立てる。
    struct CancelProbe {
        cancelled: Arc<std::sync::atomic::AtomicBool>,
        done: bool,
    }

    impl Drop for CancelProbe {
        fn drop(&mut self) {
            if !self.done {
                self.cancelled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    /// 呼ばれるたびに `swept` を鳴らす削除役（何も消さない）。
    fn notifying_pruner(swept: Arc<tokio::sync::Notify>) -> Pruner {
        Arc::new(move |_days, _today| {
            let swept = swept.clone();
            Box::pin(async move {
                swept.notify_one();
                Ok(0)
            })
        })
    }

    /// 掃除の途中で止める合図を送っても、その掃除はキャンセルされず最後まで
    /// 走り、`stop()` はその掃除が終わるまで返らない（abort しない。モジュール
    /// doc「止め方」）。順序は sleep ではなく通知で作る。
    #[tokio::test]
    async fn stop_during_a_sweep_waits_for_the_sweep_to_finish() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let prune: Pruner = {
            let (entered, release, finished, cancelled) = (
                entered.clone(),
                release.clone(),
                finished.clone(),
                cancelled.clone(),
            );
            Arc::new(move |_days, _today| {
                let (entered, release, finished, cancelled) = (
                    entered.clone(),
                    release.clone(),
                    finished.clone(),
                    cancelled.clone(),
                );
                Box::pin(async move {
                    let mut probe = CancelProbe {
                        cancelled,
                        done: false,
                    };
                    entered.notify_one();
                    release.notified().await;
                    finished.store(true, Ordering::SeqCst);
                    probe.done = true;
                    Ok(0)
                })
            })
        };
        let svc = settings_with(Some(7)).await;
        let clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
        let task =
            RetentionTask::spawn_with(move |stop| run_with(svc, prune, clock, LONG_INTERVAL, stop));

        // 削除の途中（`release` 待ち）に入ったのを確かめてから止める。
        tokio::time::timeout(STOP_DEADLINE, entered.notified())
            .await
            .expect("起動時の掃除が削除役に入る");
        // 止める合図が実際に送られたことを、合図の受け手を 1 つ足して観測する
        // （sleep で「stop() が先に走ったはず」とはしない。PR #597 のレビュー）。
        // `stop()` は合図を送ってから終わりを待つので、ここを抜けた時点で
        // `stop()` は必ず掃除の途中に呼ばれている。abort する実装なら、この
        // 時点で abort も済んでいて、掃除の future は二度と poll されない
        // （= `release` の前に落とされ、`cancelled` が立つ）。
        let mut requested = task.stop.subscribe();
        let task = Arc::new(task);
        let stopper = {
            let task = task.clone();
            tokio::spawn(async move { task.stop().await })
        };
        tokio::time::timeout(STOP_DEADLINE, requested.wait_for(|stop| *stop))
            .await
            .expect("止める合図が送られる")
            .expect("合図の Sender が生きている");
        // 掃除は `release` まで終われないので、ここで返っていたら掃除を
        // 待たずに返った（時間に依らず決まる）。
        assert!(!stopper.is_finished(), "掃除の途中で stop() が返った");
        assert!(!finished.load(Ordering::SeqCst));

        // 掃除を終わらせると、次の確認（1 時間後）を待たずに止まる。
        release.notify_one();
        tokio::time::timeout(STOP_DEADLINE, stopper)
            .await
            .expect("掃除が終われば stop() が返る")
            .expect("stop() が panic しない");
        assert!(finished.load(Ordering::SeqCst), "掃除が最後まで走った");
        assert!(!cancelled.load(Ordering::SeqCst), "掃除が途中で落とされた");
    }

    /// `stop()` が時間切れで落とされても、掃除のタスクは追い続ける: 次の
    /// `stop()` は掃除がまだ走っていれば返らず、終われば返る（PR #597 の
    /// レビュー。handle を取り出して待つ形だと、2 回目は素通りする）。
    #[tokio::test]
    async fn stop_again_after_a_timed_out_stop_still_waits_for_the_sweep() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(AtomicBool::new(false));
        let task = {
            let (entered, release, finished) = (entered.clone(), release.clone(), finished.clone());
            RetentionTask::spawn_with(move |_stop| async move {
                entered.notify_one();
                release.notified().await;
                finished.store(true, Ordering::SeqCst);
            })
        };
        tokio::time::timeout(STOP_DEADLINE, entered.notified())
            .await
            .expect("掃除が途中に入る");

        let short = Duration::from_millis(100);
        assert!(
            tokio::time::timeout(short, task.stop()).await.is_err(),
            "1 回目の stop() が掃除の途中で返った"
        );
        assert!(
            tokio::time::timeout(short, task.stop()).await.is_err(),
            "時間切れの後の stop() が掃除の途中で返った"
        );
        assert!(!finished.load(Ordering::SeqCst));

        release.notify_one();
        tokio::time::timeout(STOP_DEADLINE, task.stop())
            .await
            .expect("掃除が終われば stop() が返る");
        assert!(finished.load(Ordering::SeqCst));
        // 終わりを取った後は何度呼んでもすぐ返る。
        tokio::time::timeout(STOP_DEADLINE, task.stop())
            .await
            .expect("終わった後の stop() はすぐ返る");
    }

    /// 次の確認までの待ち（1 時間）の間に止めると、待ちを打ち切ってすぐ返る。
    #[tokio::test]
    async fn stop_while_waiting_returns_promptly() {
        let swept = Arc::new(tokio::sync::Notify::new());
        let svc = settings_with(Some(7)).await;
        let clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
        let prune = notifying_pruner(swept.clone());
        let task =
            RetentionTask::spawn_with(move |stop| run_with(svc, prune, clock, LONG_INTERVAL, stop));
        tokio::time::timeout(STOP_DEADLINE, swept.notified())
            .await
            .expect("起動時の掃除が走る");
        tokio::time::timeout(STOP_DEADLINE, task.stop())
            .await
            .expect("待ちの間に止めればすぐ返る");
    }

    /// 合図を送らずに `Sender` を drop したら（タスクの最初の poll より前に持ち主が
    /// いなくなった）、掃除を 1 回も走らせずに止まる。値は `false` のままなので、
    /// 値だけを見ると掃除を 1 回まるごと走らせる（PR #597 のレビュー）。
    #[tokio::test]
    async fn a_sender_dropped_before_the_first_poll_runs_no_sweep() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let sweeps = Arc::new(AtomicUsize::new(0));
        let prune: Pruner = {
            let sweeps = sweeps.clone();
            Arc::new(move |_days, _today| {
                sweeps.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(0) })
            })
        };
        let svc = settings_with(Some(7)).await;
        let clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
        let (sender, receiver) = watch::channel(false);
        drop(sender);
        tokio::time::timeout(
            STOP_DEADLINE,
            run_with(svc, prune, clock, LONG_INTERVAL, receiver),
        )
        .await
        .expect("持ち主がいなければすぐ止まる");
        assert_eq!(
            sweeps.load(Ordering::SeqCst),
            0,
            "持ち主が消えた後に掃除した"
        );
    }

    /// 合図の `Sender` を drop しても（持ち主がいなくなった）ループは止まる。
    #[tokio::test]
    async fn dropping_the_sender_stops_the_loop() {
        let swept = Arc::new(tokio::sync::Notify::new());
        let svc = settings_with(Some(7)).await;
        let clock = Arc::new(ManualClock::new(DAY1_MS, OFFSET_MS));
        let (sender, receiver) = watch::channel(false);
        let handle = tokio::spawn(run_with(
            svc,
            notifying_pruner(swept.clone()),
            clock,
            LONG_INTERVAL,
            receiver,
        ));
        tokio::time::timeout(STOP_DEADLINE, swept.notified())
            .await
            .expect("起動時の掃除が走る");
        drop(sender);
        tokio::time::timeout(STOP_DEADLINE, handle)
            .await
            .expect("Sender の drop で止まる")
            .expect("ループが panic しない");
    }
}
