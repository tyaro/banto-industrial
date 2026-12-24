//! [`crate::TsQuery::read_rows`]: 任意の行の区間で 1 時間（行の境の時間だけ 1 分）の集計を合わせ、積算を行の境で続ける
//! 汎用の読みの口（#1232 段 2a、docs/chronogazer/report-design.md §6.1・§6.2・§6.3、
//! historian-archive-design.md §5・§6・§7）。帳票のこと（集計の種類・末尾の行・欠測の印・注記）は
//! ここに置かず、ChronoGazer の側（段 2b）が持つ（オーナー決定 2026-12-08、帳票の設計書 §10 の 14）。
//! トレンドの長い期間などにも使える形。
//!
//! ## 行の区間
//!
//! 行は `[start_ms, end_ms)` の並び（昇順・重ならない。間が空いてもよい）。長さは行ごとに違って
//! よい（ローカルの 0 時を日ごとに UTC へ変換した 23・25 時間の日）。両端は **UTC の分**に
//! そろっていなければならず、そろわなければ [`TsQueryError::InvalidInput`] で断る（1 分より細かい
//! 集計は無い）。
//!
//! ## 桶の幅（#1628、docs/chronogazer/report-day-boundary-design.md §5）
//!
//! 1 時間の集計は正時でない境（08:30 など）で分けられないので、**境が途中（正時でない位置）に入る
//! 1 時間だけ 1 分の桶**、ほかは 1 時間の桶にする（[`BucketWidths`]）。見るのは全部の行の頭と
//! 終わり（間の空いた行の境も）と窓の両端だけで、元の状態（締めた・締める前・重なり）には
//! 依らない。同じ行なら、締める前・締めた後・SQLite を消した後で同じ桶を同じ順に足すので、浮動
//! 小数の和まで同じ値になる。境が全部正時なら 1 時間の桶だけで、1 分の集計は開かない。
//!
//! ## 集計の行を集める（窓 `[最初の行の頭, 最後の行の終わり)`）
//!
//! 元・読み分け・欠測・範囲の固定は [`crate::TsQuery::read_decimated`] の 2 段目
//! （[`crate::archive_decimate`] の `Query`）と同じ関数で決める（historian §6）。グループごとに元を
//! 集め、1 つの元だけの区間はその元だけ、元の範囲が交わる区間は突き合わせて、**1 つのタグ・1 つの元・
//! 1 つの桶ごとの集計の行**（`banto_tarchive::AggPiece`）にする:
//!
//! - **締めた元**（Archive）: 1 時間の桶は 2 段目の `agg1h`、1 分の桶は `agg1m` の行をそのまま
//!   （`visit_agg_tags`、大きさと SHA-256 を先に確かめる）。使う桶のある成果物だけを開く。欠測が
//!   隠しうる桶だけ（その桶の幅で）生の値で読み（隠される行があれば誤り）、下と同じく行にする
//!   （[`ArchivePlan`]）。窓の両端は分で、端の時間は 1 分の桶なので、端で切れる桶は無い。
//! - **締める前の元**（Tstore）: SQLite の生の値を流して読み、同じ足し方
//!   （`banto_tarchive::AggPieceBuilder`、書き出しと同じ `Acc`）でその場で行にする。同じ元の同じ
//!   桶なので、締めた後の `agg1h`・`agg1m` の行と同じ値になる（SQLite を消した後も同じ）。
//! - **時刻の重なる元**（同じグループ。時計の戻り・作り直したファイル）: 重なる組を、覆っている
//!   元の集合が変わる時刻で区切り（`archive_decimate::segments`）、1 つの元だけの区間は上の 2 つの
//!   読みをその区間に切って使う。2 つ以上の元が重なる区間だけ、③b-2（補正の集計の配線）が済む
//!   までは**生の値から集計し直す**（帳票の設計書 §6.1 の 2）: 区間の行を `read_range` と同じ規則
//!   （同じ時刻は後から書かれた元の行をまるごと）で突き合わせる。続いた同じ元・同じ桶の行ごとに
//!   1 つの集計の行にする（行の周期・型・単位はその元のもの）。行は時刻で重ならないので、
//!   `roll_up` の重なりの拒否に当たらない。
//!   - 締めた元の、切れ目の掛かる桶の集計は区間の外の行も含むので使わず、区間の中の行だけを生の値で
//!     読む。切れ目が桶の境ちょうどなら集計のまま。
//!   - **区間の境では集計の行を閉じない**（`Runs::flush` は組の終わりだけ）: 境をまたいで同じ元・
//!     同じ桶の行が続けば 1 つの集計の行のまま。元の範囲は SQLite なら行の最初と最後、締めた元なら
//!     印の範囲なので、区切る時刻は締める前と後で違いうる。集計の行の切れ方を行の並びだけで決める
//!     ことで、和の丸めまで同じになる。
//!
//! ## グループをまたぐ重なり（#1437、帳票の設計書 §6.3）
//!
//! 今のほかの読み（`read_range` など）は 1 つのグループの鍵だけを読むので、同じタグが別の鍵の
//! グループへ移った後に時計が戻っても、旧・新のグループの値を突き合わせない（そもそも旧い
//! グループを読まない）。この口は**グループの鍵の並び**を受け、各タグをそのすべてのグループで
//! 読む。タグごとに、違うグループの読みの単位（1 つの元・重なる組）の値の時刻の範囲が交われば、
//! そのつながりだけ、そのタグの生の値を読み単位ごとに上の規則で突き合わせてから、グループを
//! またいで**同じ時刻は後から書かれた元**（historian §7 の順: 連番 → `created_at_ms` → id。
//! 読み分けの `route_sources` の順。同じ元の 2 つのグループなら並びの後ろのグループ）の**値**を
//! 採る（違うグループの NULL では消さない）。集計の行は値を採った元の周期・型で作るので、積算・
//! 1 だった時間も行ごとにその元の周期で数える。前の値の候補も同じ読みから選ぶ。
//!
//! ## 行に合わせる（`roll_up` を行ごとに）
//!
//! 行ごとに、`[start, end)` に入る桶の集計の行を `roll_up`（幅 = 行の長さ、ずらし = 行の頭）で
//! 合わせる。固定の幅で日を刻まないので、23・25 時間の行も境がそのまま。**積算のカウンタの差分は
//! 行の境をまたいで続ける**: 前の行（間の空いた行の間の値も含む）の最後の値を次の行の前の値として
//! 渡すので、境の増分・欠測をまたぐ増分は後ろの行に 1 度だけ載る。
//!
//! ## 最初の行の前の値（帳票の設計書 §6.2）
//!
//! リングカウンタのタグだけ、最初の行の頭から `prev_lookback_ms`（呼ぶ側の上限。1 時間の倍数だけ受ける。帳票は 31 日）まで、
//! 1 日ずつさかのぼって同じ読みで最後の値を探す（見つけたら止める）。下限は「最初の行の頭 − 上限」
//! ちょうど（08:30 始まりなら 31 日前の 08:30:00 の値は対象、08:29:59 は対象外）。窓の内側の境は
//! 正時にそろえる（1 分の桶で読む時間は最初の行の頭と下限の時間だけ）。上限の中に無ければ
//! [`TagRows::prev_not_found`] を立て、最初の行は行の中の増分だけになる。さかのぼった窓の読めない
//! 元のうち、見つけた値より後に掛かるもの（それより新しい値を隠しうる）は [`TagRows::unreadable`]
//! に入れる。
//!
//! ## 返すもの
//!
//! タグ × 行ごとに `roll_up` の結果（無ければ `None` = 記録なし）と、有効な時間・区間の長さ
//! （[`RowValue::valid_ms`]・[`RowValue::length_ms`]、一部欠けの判定）。タグごとに単位の区間、
//! 前の値が無かった印、古い値を隠さなかった読めない元（読み分けの `gaps`。求めた全部のグループの
//! 分をどのタグにも）。古い値を隠しうる読めない元は今の読みと同じく [`TsQueryError::Archive`]。
//! 隠しうるかは求めた全部のグループの読めない元と突き合わせる（g1 → g2 へ移ったタグの古い g1 の
//! 値を、g2 だけを持つ新しい読めない元が隠しうるときも誤り）。
//!
//! ## セッションと鮮度（#1232 年報の計測、2026-12-08）
//!
//! 窓ごとの元の一覧（候補の SQLite の id・`data_version`、印とその確かめ。`archive_raw::load`）は
//! [`crate::RowsSession`] の中で**範囲 `(from_ms, to_ms)` がちょうど同じ**ときだけ使い回す
//! （`archive_raw::LoadCache`）。帳票はグループの候補の集合ごとに `read_rows` を呼ぶので、同じ窓
//! （主の窓・さかのぼりの 1 日ずつの窓）を何度も集めていた（年報 100 項目・5 グループで約 7 秒）。
//! 広い範囲の結果を狭い範囲に流用しない。読む元の選び方（`route_sources`・`valid_manifest`）・
//! 隠しうるかの確かめ（#1437）・読めない元の扱いは使い回しても同じ関数で同じ入力から決まる。
//!
//! 鮮度: 1 回の読みでも、版を見て読み分けてから実際に読むまでに時間差がある（`archive_raw` の
//! 冒頭「Versions are read once」）。セッションはその時間差を 1 回の帳票の計算の間に延ばすだけで、
//! その間に書かれた行・締めた日の**読み分け**は「セッションで最初にその窓を集めた時の様子」で
//! 決まる（その時 2 段目へ回した元は、後で SQLite に書かれても 2 段目から読む）。固定するのは
//! **元の選び方**だけで、値全体のスナップショットではない: Tstore へ回した元は読む時に開き直し
//! （id で差し替えを断る規則 `open_tstore_source` はそのまま）、その後に同じ id へ書き足された
//! 行も読む。2 段目へ回した元は最初の印を使い続ける。同じ帳票の中でも元によって更新の見え方が
//! 違いうるので、帳票の完成版の元の確定（#1232 段 4）にはこのセッションの値をそのまま信じず、
//! 使った元の記録（下）で「全部 2 段目から読んだ」ときだけ完成させる。セッションは
//! 1 回の要求の外へ持ち出さない（要求の間で覚えない。ファイルの大きさ・時刻で覚える形は入れない）。
//! [`crate::TsQuery::read_rows`] は呼ぶたびに使い捨てのセッションを作るので、今までと同じ。
//!
//! ## 使った元の記録（#1232 段 4a）
//!
//! 窓ごとに、その窓で作った読み分けと、グループごとに実際に読む元（`collect_pieces` の元）・
//! 読めない元（`find_gaps`）をセッションに記録する（[`crate::RowsSession::used_sources`]。形・
//! 比べ直しの規則・「全部 2 段目」の意味は [`mod@crate::used`]）。セッションの写しを使った窓でも、
//! 記録はその読みが組み立てた一覧から取る。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use banto_tarchive::{
    bucket_start, roll_up, visit_agg_tags, visit_raw_tags, AggPiece, AggPieceBuilder, AggVisit,
    ArchiveDir, ArtifactEntry, ArtifactKind, Integration, PrevValue, RawVisit, RollupSpec, HOUR_MS,
    MINUTE_MS,
};
use banto_tstore::{DataPlace, TsReader};

use crate::archive_decimate::{
    clamp_i64, overlap_groups, segments, AggPlan, Budgets, Cuts, Piece, PieceKind, Query,
};
use crate::archive_raw::{
    find_gaps, open_tstore_source, raw_gaps, FoundManifest, Gap, LoadCache, Routing,
};
use crate::error::TsQueryError;
use crate::raw::visit_file_rows;
use crate::types::{RawGap, RowRange, RowTag, RowValue, TagRows};
use crate::units::SpanBuilder;
use crate::used::{window_sources, GroupUse, UsedRecorder};

/// さかのぼって前の値を探す 1 回の窓の幅。
const LOOKBACK_STEP_MS: i64 = 86_400_000;

/// 窓の桶の幅（モジュール冒頭「桶の幅」）: 境が途中に入る 1 時間だけ 1 分、ほかは 1 時間。
#[derive(Debug, Clone, PartialEq, Eq)]
struct BucketWidths {
    /// 1 分の桶にする 1 時間の番号（`t.div_euclid(HOUR_MS)`）。昇順・重複なし。
    minute_hours: Vec<i64>,
}

impl BucketWidths {
    /// 窓 `[from_ms, end_ms)` と行の境だけから決める。
    fn new(from_ms: i64, end_ms: i64, rows: &[RowRange]) -> Self {
        let mut minute_hours: Vec<i64> = rows
            .iter()
            .flat_map(|r| [r.start_ms, r.end_ms])
            .chain([from_ms, end_ms])
            .filter(|t| t.rem_euclid(HOUR_MS) != 0)
            .map(|t| t.div_euclid(HOUR_MS))
            .collect();
        minute_hours.sort_unstable();
        minute_hours.dedup();
        Self { minute_hours }
    }

    fn is_minute(&self, t_ms: i64) -> bool {
        self.minute_hours
            .binary_search(&t_ms.div_euclid(HOUR_MS))
            .is_ok()
    }

    /// `t_ms` の入る桶の幅。
    fn width_at(&self, t_ms: i64) -> i64 {
        if self.is_minute(t_ms) {
            MINUTE_MS
        } else {
            HOUR_MS
        }
    }

    /// 1 分の桶にする時間 `[頭, 頭 + 1 時間)`（昇順）。
    fn minute_ranges(&self) -> impl Iterator<Item = (i128, i128)> + '_ {
        let hour = i128::from(HOUR_MS);
        self.minute_hours
            .iter()
            .map(move |&h| (i128::from(h) * hour, (i128::from(h) + 1) * hour))
    }
}

/// 1 つの締めた元の、集計から読む桶と生の値で読む区間。1 時間の桶と 1 分の桶のそれぞれを、
/// トレンドと同じ [`AggPlan`]（窓の中にまるごと入り、欠測が隠しえない桶だけ集計から）で決める。
/// 窓のどの時刻も、集計の桶 1 つか生の値の区間 1 つのどちらかだけに入る。
struct ArchivePlan {
    widths: BucketWidths,
    /// 1 時間の桶（1 分の桶にする時間は除いてある）。
    hour: AggPlan,
    minute: AggPlan,
    use_hour: bool,
    use_minute: bool,
    /// 生の値で読む区間（昇順・重ならない半開区間）。
    raw_ranges: Vec<(i64, i64)>,
}

impl ArchivePlan {
    /// `[start, last]` は元の（窓と、重なりの区間に切った）範囲、`hiding` は欠測が隠しうる区間、
    /// `cuts` は元を途中で区切った切れ目（掛かる桶は 1 時間も 1 分も生の値で読む）。
    fn new(
        from_ms: i64,
        to_ms: i64,
        widths: &BucketWidths,
        hiding: &[(i64, i64, usize)],
        (start, last): (i64, i64),
        cuts: Cuts,
    ) -> Self {
        let end = i128::from(last) + 1;
        let minute = AggPlan::new(from_ms, to_ms, MINUTE_MS, hiding, cuts);
        let hour_all = AggPlan::new(from_ms, to_ms, HOUR_MS, hiding, cuts);
        let mut hour_skips = hiding.to_vec();
        hour_skips.extend(
            widths
                .minute_ranges()
                .map(|(lo, hi)| (clamp_i64(lo), clamp_i64(hi), 0)),
        );
        let hour = AggPlan::new(from_ms, to_ms, HOUR_MS, &hour_skips, cuts);

        let mut use_minute = false;
        let mut raw_ranges: Vec<(i64, i64)> = Vec::new();
        let mut add = |plan: &AggPlan, lo: i128, hi: i128| {
            let (lo, hi) = (lo.max(i128::from(start)), hi.min(end));
            if lo >= hi {
                return false;
            }
            for (s, e) in plan.raw_ranges(clamp_i64(lo), hi) {
                match raw_ranges.last_mut() {
                    Some(prev) if s <= prev.1 => prev.1 = prev.1.max(e),
                    _ => raw_ranges.push((s, e)),
                }
            }
            plan.uses_any(clamp_i64(lo), clamp_i64(hi - 1))
        };
        let mut cursor = i128::from(start);
        for (lo, hi) in widths.minute_ranges() {
            add(&hour_all, cursor, lo);
            use_minute |= add(&minute, lo, hi);
            cursor = cursor.max(hi);
        }
        add(&hour_all, cursor, end);
        Self {
            use_hour: hour.uses_any(start, last),
            use_minute,
            widths: widths.clone(),
            hour,
            minute,
            raw_ranges,
        }
    }

    /// 幅 `bucket_ms` の成果物の、頭が `bucket` の桶を使うか。
    fn uses(&self, bucket_ms: i64, bucket: i64) -> bool {
        if bucket_ms == MINUTE_MS {
            self.widths.is_minute(bucket) && self.minute.uses(bucket)
        } else {
            self.hour.uses(bucket)
        }
    }
}

/// 値を出した元（書いた順の番号、グループの番号）。順序は書いた順 → グループの並び。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    order: usize,
    group: usize,
}

/// 1 つのタグの集計の行と、その値の保存時の単位・読みの単位の番号。
#[derive(Debug, Clone)]
struct Built {
    piece: AggPiece,
    unit: Option<String>,
    read_unit: usize,
}

/// 読みの単位（1 つの元、または重なる元の組。グループごと）。
struct ReadUnit {
    group: usize,
    orders: Vec<usize>,
    lo: i64,
    hi: i64,
}

/// 1 つの元の行の周期・タグごとの型・単位（[`Piece`] から写す。読みの閉包へ渡せる形）。
#[derive(Debug, Clone)]
struct SlotInfo {
    period_ms: u32,
    data_types: Vec<Option<String>>,
    units: Vec<Option<String>>,
}

impl SlotInfo {
    fn of(piece: &Piece<'_>) -> Self {
        Self {
            period_ms: u32::try_from(piece.period_ms).unwrap_or(u32::MAX),
            data_types: piece.data_types.clone(),
            units: piece.units.clone(),
        }
    }
}

/// タグごとに、続いた同じ元・同じ桶の値を 1 つの集計の行にまとめる。
struct Runs<'w> {
    widths: &'w BucketWidths,
    current: Vec<Option<(Slot, AggPieceBuilder, Option<String>)>>,
    built: Vec<Vec<Built>>,
    read_unit: usize,
}

impl<'w> Runs<'w> {
    fn new(tag_count: usize, widths: &'w BucketWidths) -> Self {
        Self {
            widths,
            current: vec![None; tag_count],
            built: vec![Vec::new(); tag_count],
            read_unit: 0,
        }
    }

    /// タグ `tag` の値（時刻の昇順に呼ぶ）。`info_tag` は `info` の中のタグの番号。
    fn push(
        &mut self,
        tag: usize,
        slot: Slot,
        info: &SlotInfo,
        info_tag: usize,
        ptime_ms: i64,
        value: f64,
    ) {
        // 幅は時刻の入る 1 時間だけで決まるので、桶の頭が同じなら幅も同じ。
        let bucket_ms = self.widths.width_at(ptime_ms);
        let bucket = bucket_start(ptime_ms, bucket_ms);
        if let Some((s, builder, _)) = &mut self.current[tag] {
            if *s == slot && builder.bucket_start_ms() == bucket {
                builder.add(ptime_ms, value);
                return;
            }
        }
        self.flush_tag(tag);
        let data_type = info
            .data_types
            .get(info_tag)
            .cloned()
            .flatten()
            .unwrap_or_default();
        let unit = info.units.get(info_tag).cloned().flatten();
        self.current[tag] = Some((
            slot,
            AggPieceBuilder::new(bucket_ms, info.period_ms, &data_type, ptime_ms, value),
            unit,
        ));
    }

    /// 2 段目の `agg1h`・`agg1m` の行をそのまま。
    fn add_piece(&mut self, tag: usize, piece: AggPiece, unit: Option<String>) {
        self.built[tag].push(Built {
            piece,
            unit,
            read_unit: self.read_unit,
        });
    }

    fn flush_tag(&mut self, tag: usize) {
        if let Some((_, builder, unit)) = self.current[tag].take() {
            self.built[tag].push(Built {
                piece: builder.finish(),
                unit,
                read_unit: self.read_unit,
            });
        }
    }

    fn flush(&mut self) {
        for tag in 0..self.current.len() {
            self.flush_tag(tag);
        }
    }
}

/// 1 つの窓の読み（タグごとの集計の行、読めない元）。
struct WindowRead {
    per_tag: Vec<Vec<Built>>,
    gaps: Vec<RawGap>,
}

/// [`crate::TsQuery::read_rows`]（モジュール冒頭）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_rows(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    loads: &LoadCache,
    used: &UsedRecorder,
    group_keys: &[String],
    tags: &[RowTag],
    rows: &[RowRange],
    prev_lookback_ms: i64,
    budgets: Budgets,
) -> Result<Vec<TagRows>, TsQueryError> {
    check_input(group_keys, tags, rows, prev_lookback_ms)?;
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return Ok(tags
            .iter()
            .map(|tag| TagRows {
                tag_key: tag.tag_key.clone(),
                rows: Vec::new(),
                prev: None,
                prev_not_found: matches!(tag.integration, Integration::RingCounter { .. }),
                unreadable: Vec::new(),
                unit_spans: Vec::new(),
            })
            .collect());
    };
    let keys: Vec<String> = tags.iter().map(|t| t.tag_key.clone()).collect();
    let main = read_window(
        place,
        root,
        loads,
        used,
        group_keys,
        &keys,
        first.start_ms,
        last.end_ms,
        rows,
        budgets,
    )
    .await?;

    // リングカウンタだけ、最初の行の前の値をさかのぼって探す（モジュール冒頭）。
    let ring: Vec<usize> = (0..tags.len())
        .filter(|&t| matches!(tags[t].integration, Integration::RingCounter { .. }))
        .collect();
    let mut prevs: Vec<Option<PrevValue>> = vec![None; tags.len()];
    let mut lookback_gaps: Vec<Vec<RawGap>> = vec![Vec::new(); tags.len()];
    if !ring.is_empty() && prev_lookback_ms > 0 {
        let ring_keys: Vec<String> = ring.iter().map(|&t| keys[t].clone()).collect();
        // 上限は 1 時間の倍数なので下限も分にそろう（i64 の下限で切れたときだけ切り上げる）。
        let limit = ceil_to_minute(first.start_ms.saturating_sub(prev_lookback_ms));
        let mut chunk_end = first.start_ms;
        while chunk_end > limit && ring.iter().any(|&t| prevs[t].is_none()) {
            // 内側の境は正時（最初の窓だけ、最初の行の頭の端数の分だけ長い）。
            let chunk_start = floor_to_hour(chunk_end.saturating_sub(LOOKBACK_STEP_MS)).max(limit);
            let window = read_window(
                place,
                root,
                loads,
                used,
                group_keys,
                &ring_keys,
                chunk_start,
                chunk_end,
                &[],
                budgets,
            )
            .await?;
            for (k, &t) in ring.iter().enumerate() {
                if prevs[t].is_some() {
                    continue;
                }
                let found = window.per_tag[k]
                    .iter()
                    .max_by_key(|b| b.piece.last_ptime_ms)
                    .map(|b| PrevValue {
                        ptime_ms: b.piece.last_ptime_ms,
                        value: b.piece.last_value,
                        data_type: b.piece.data_type.clone(),
                    });
                // 見つけた値より後に掛かる読めない元は、より新しい値を隠しうる。
                lookback_gaps[t].extend(
                    window
                        .gaps
                        .iter()
                        .filter(|g| found.as_ref().is_none_or(|p| g.end_ms > p.ptime_ms))
                        .cloned(),
                );
                prevs[t] = found;
            }
            chunk_end = chunk_start;
        }
    }

    let mut out = Vec::with_capacity(tags.len());
    for ((t, tag), mut built) in tags.iter().enumerate().zip(main.per_tag) {
        built.sort_by_key(|b| (b.piece.first_ptime_ms, b.piece.last_ptime_ms));
        let mut before = prevs[t].clone();
        let mut units = SpanBuilder::new(1);
        let mut values = Vec::with_capacity(rows.len());
        let mut i = 0;
        for row in rows {
            // 行の前（間の空いた行の間を含む）の値は、次の行の前の値として続ける。
            // 頭をまたぐ桶は `BucketWidths` が作らない。あれば `roll_up` へ渡して断らせる。
            while i < built.len() && bucket_end(&built[i].piece) <= row.start_ms {
                before = Some(prev_of(&built[i].piece));
                i += 1;
            }
            let mut j = i;
            while j < built.len() && built[j].piece.bucket_start_ms < row.end_ms {
                j += 1;
            }
            let pieces: Vec<AggPiece> = built[i..j].iter().map(|b| b.piece.clone()).collect();
            let spec = row_spec(row, tag.integration);
            let rolled = roll_up(&pieces, before.as_ref(), &spec).map_err(|source| {
                TsQueryError::Rollup {
                    tag_key: tag.tag_key.clone(),
                    source,
                }
            })?;
            for b in &built[i..j] {
                units.push(0, b.piece.first_ptime_ms, &b.unit);
                units.push(0, b.piece.last_ptime_ms, &b.unit);
                before = Some(prev_of(&b.piece));
            }
            i = j;
            values.push(RowValue {
                start_ms: row.start_ms,
                end_ms: row.end_ms,
                rolled: rolled.into_iter().next(),
            });
        }
        let is_ring = ring.contains(&t);
        let mut unreadable = main.gaps.clone();
        unreadable.append(&mut lookback_gaps[t]);
        out.push(TagRows {
            tag_key: tag.tag_key.clone(),
            rows: values,
            prev: prevs[t].clone(),
            prev_not_found: is_ring && prevs[t].is_none(),
            unreadable,
            unit_spans: units.finish().pop().unwrap_or_default(),
        });
    }
    Ok(out)
}

pub(crate) fn check_input(
    group_keys: &[String],
    tags: &[RowTag],
    rows: &[RowRange],
    prev_lookback_ms: i64,
) -> Result<(), TsQueryError> {
    let invalid = |m: String| Err(TsQueryError::InvalidInput(m));
    if group_keys.is_empty() {
        return invalid("グループの鍵がありません".to_string());
    }
    if prev_lookback_ms < 0 {
        return invalid(format!(
            "前の値をさかのぼる上限 {prev_lookback_ms} ms が負です"
        ));
    }
    if prev_lookback_ms % HOUR_MS != 0 {
        return invalid(format!(
            "前の値をさかのぼる上限 {prev_lookback_ms} ms は 1 時間（{HOUR_MS} ms）の倍数にしてください"
        ));
    }
    for row in rows {
        if row.start_ms >= row.end_ms {
            return invalid(format!(
                "行の区間 [{}, {}) が空です",
                row.start_ms, row.end_ms
            ));
        }
        if row.start_ms.rem_euclid(MINUTE_MS) != 0 || row.end_ms.rem_euclid(MINUTE_MS) != 0 {
            return invalid(format!(
                "行の区間 [{}, {}) が UTC の分にそろっていません（1 分より細かい境の行は集計から作れません）",
                row.start_ms, row.end_ms
            ));
        }
    }
    for pair in rows.windows(2) {
        if pair[1].start_ms < pair[0].end_ms {
            return invalid(format!(
                "行の区間が昇順でないか重なっています（[{}, {}) の後に [{}, {})）",
                pair[0].start_ms, pair[0].end_ms, pair[1].start_ms, pair[1].end_ms
            ));
        }
    }
    // 積算の設定の誤りは、読む前に（行が無くても）断る。
    if let Some(row) = rows.first() {
        for tag in tags {
            roll_up(&[], None, &row_spec(row, tag.integration)).map_err(|source| {
                TsQueryError::Rollup {
                    tag_key: tag.tag_key.clone(),
                    source,
                }
            })?;
        }
    }
    Ok(())
}

/// 行の区間をそのまま 1 つの区間にする `roll_up` の指定（幅 = 行の長さ、ずらし = 行の頭）。
fn row_spec(row: &RowRange, integration: Integration) -> RollupSpec {
    RollupSpec {
        width_ms: row.end_ms - row.start_ms,
        offset_ms: row.start_ms,
        from_ms: row.start_ms,
        to_ms: row.end_ms,
        integration,
    }
}

fn prev_of(piece: &AggPiece) -> PrevValue {
    PrevValue {
        ptime_ms: piece.last_ptime_ms,
        value: piece.last_value,
        data_type: piece.data_type.clone(),
    }
}

/// 集計の行の桶の終わり（含まない）。
fn bucket_end(piece: &AggPiece) -> i64 {
    piece.bucket_start_ms.saturating_add(piece.bucket_ms)
}

fn ceil_to_minute(t: i64) -> i64 {
    match t.rem_euclid(MINUTE_MS) {
        0 => t,
        over => t.saturating_add(MINUTE_MS - over),
    }
}

/// 正時へ切り下げる（i64 に収まらなければそのまま）。
fn floor_to_hour(t: i64) -> i64 {
    t.checked_sub(t.rem_euclid(HOUR_MS)).unwrap_or(t)
}

/// 窓 `[from_ms, end_ms)`（どちらも UTC の分）の、タグごとの集計の行（モジュール冒頭）。`rows` は
/// 桶の幅を決める行の境（[`BucketWidths`]。さかのぼりの窓は両端だけなので空）。
#[allow(clippy::too_many_arguments)]
async fn read_window(
    place: &DataPlace,
    root: &Arc<dyn ArchiveDir>,
    loads: &LoadCache,
    used: &UsedRecorder,
    group_keys: &[String],
    tag_keys: &[String],
    from_ms: i64,
    end_ms: i64,
    rows: &[RowRange],
    budgets: Budgets,
) -> Result<WindowRead, TsQueryError> {
    let to_ms = end_ms - 1;
    let widths = BucketWidths::new(from_ms, end_ms, rows);
    // 同じセッションの同じ窓なら、元の一覧と印は最初の読みのものを使う（モジュール冒頭「セッションと鮮度」）。
    let loaded = loads.load(place, root, from_ms, to_ms).await?;
    let (sources, markers) = (&loaded.sources, &loaded.markers);
    let routing = Routing::new(sources, markers);
    let routes = routing.routes(markers);
    let gaps: Vec<Vec<Gap>> = group_keys
        .iter()
        .map(|g| find_gaps(&routes, markers, g, from_ms, to_ms))
        .collect();
    // 隠しうるかの確かめは、求めた**ほかのグループ**の読めない元とも突き合わせる（#1437）。
    // タグが g1 → g2 へ移った後、g2 だけを持つ新しい元が読めないと、その範囲の古い g1 の値は
    // 正しい値と限らない。順（`route_sources` の順）はグループをまたいで同じなので、同じ規則
    // （`Gap::hides`: 後から書かれた元の範囲に入る、前に書かれた元の値）で比べる。順の分からない
    // 元（読めない印だけ）は、どのグループの一覧にも既にある。
    let hiding: Vec<Vec<Gap>> = gaps
        .iter()
        .enumerate()
        .map(|(gi, own)| {
            let mut all = own.clone();
            for (gj, other) in gaps.iter().enumerate() {
                if gj == gi {
                    continue;
                }
                for gap in other {
                    if gap.order.is_some() && !all.iter().any(|g| g.same_span(gap)) {
                        all.push(gap.clone());
                    }
                }
            }
            all
        })
        .collect();
    let queries: Vec<Query<'_>> = group_keys
        .iter()
        .zip(&hiding)
        .map(|(group_key, gaps)| Query {
            place,
            sources,
            markers,
            routing: &routing,
            routes: &routes,
            gaps,
            group_key,
            tag_keys,
            from_ms,
            to_ms,
            budgets,
        })
        .collect();
    let mut pieces = Vec::with_capacity(queries.len());
    for query in &queries {
        pieces.push(query.collect_pieces().await?);
    }
    // 使った元の記録（`crate::used`）: この窓で作った読み分けと、グループごとに読む元・読めない元。
    let uses: Vec<GroupUse<'_>> = group_keys
        .iter()
        .zip(&pieces)
        .zip(&gaps)
        .map(|((group_key, pieces), gaps)| GroupUse {
            group_key,
            orders: pieces.iter().map(|p| p.order).collect(),
            gaps,
        })
        .collect();
    used.record(from_ms, end_ms, group_keys, window_sources(&routes, &uses));

    let mut runs = Runs::new(tag_keys.len(), &widths);
    let mut units: Vec<ReadUnit> = Vec::new();
    for (gi, query) in queries.iter().enumerate() {
        let spans = query.spans(&pieces[gi]);
        for group in overlap_groups(&pieces[gi]) {
            let lo = group.iter().filter_map(|p| p.span).map(|s| s.0).min();
            let hi = group.iter().filter_map(|p| p.span).map(|s| s.1).max();
            let (Some(lo), Some(hi)) = (lo, hi) else {
                continue;
            };
            runs.read_unit = units.len();
            units.push(ReadUnit {
                group: gi,
                orders: group.iter().map(|p| p.order).collect(),
                lo,
                hi,
            });
            // 時刻の順に: 1 つの元だけの区間はその元だけ、2 つ以上の区間は突き合わせて読む。
            // 区間の境では `flush` しない（モジュール冒頭「時刻の重なる元」）。
            for segment in segments(&group) {
                match segment.pieces.as_slice() {
                    [piece] => match &piece.kind {
                        PieceKind::Tstore(index) => {
                            query
                                .rows_tstore(gi, *index, piece, segment.span, &mut runs)
                                .await?
                        }
                        PieceKind::Archive { found, entry } => {
                            query
                                .rows_archive(gi, piece, segment.span, found, entry, &mut runs)
                                .await?
                        }
                    },
                    covering => {
                        let orders = covering.iter().map(|p| p.order).collect();
                        let merged = query.merge_overlap(orders, segment.span, &spans).await?;
                        for (ptime_ms, (order, values)) in merged {
                            let Some(piece) = covering.iter().find(|p| p.order == order) else {
                                continue;
                            };
                            let info = SlotInfo::of(piece);
                            let slot = Slot { order, group: gi };
                            for (tag, value) in values.iter().enumerate() {
                                if let Some(value) = *value {
                                    runs.push(tag, slot, &info, tag, ptime_ms, value);
                                }
                            }
                        }
                    }
                }
            }
            runs.flush();
        }
    }

    let mut per_tag = runs.built;
    for (t, built) in per_tag.iter_mut().enumerate() {
        resolve_cross_group(&queries, &pieces, &units, &widths, t, built).await?;
    }
    Ok(WindowRead {
        per_tag,
        gaps: gaps.iter().flat_map(|g| raw_gaps(g)).collect(),
    })
}

/// タグ `t` の、違うグループの読みの単位どうしの時刻の重なり（#1437、モジュール冒頭）を、その
/// タグの生の値から突き合わせ直す。
async fn resolve_cross_group(
    queries: &[Query<'_>],
    pieces: &[Vec<Piece<'_>>],
    units: &[ReadUnit],
    widths: &BucketWidths,
    t: usize,
    built: &mut Vec<Built>,
) -> Result<(), TsQueryError> {
    let mut spans: BTreeMap<usize, (i64, i64)> = BTreeMap::new();
    for b in built.iter() {
        let span = spans
            .entry(b.read_unit)
            .or_insert((b.piece.first_ptime_ms, b.piece.last_ptime_ms));
        span.0 = span.0.min(b.piece.first_ptime_ms);
        span.1 = span.1.max(b.piece.last_ptime_ms);
    }
    let groups: BTreeSet<usize> = spans.keys().map(|&u| units[u].group).collect();
    if groups.len() < 2 {
        return Ok(());
    }
    let mut list: Vec<(usize, (i64, i64))> = spans.into_iter().collect();
    list.sort_by_key(|&(u, span)| (span, u));
    let mut chains: Vec<Vec<usize>> = Vec::new();
    let mut chain_end = i64::MIN;
    for (u, (start, end)) in list {
        match chains.last_mut() {
            Some(chain) if start <= chain_end => {
                chain.push(u);
                chain_end = chain_end.max(end);
            }
            _ => {
                chains.push(vec![u]);
                chain_end = end;
            }
        }
    }

    for chain in chains {
        let chain_groups: BTreeSet<usize> = chain.iter().map(|&u| units[u].group).collect();
        if chain_groups.len() < 2 {
            continue;
        }
        let mut values: BTreeMap<i64, (Slot, f64)> = BTreeMap::new();
        for &u in &chain {
            let unit = &units[u];
            let query = &queries[unit.group];
            let single = [query.tag_keys[t].clone()];
            let one = Query {
                tag_keys: &single,
                ..*query
            };
            let spans = one.spans(&pieces[unit.group]);
            let merged = one
                .merge_overlap(unit.orders.clone(), (unit.lo, unit.hi), &spans)
                .await?;
            for (ptime_ms, (order, row)) in merged {
                let Some(value) = row.first().copied().flatten() else {
                    continue;
                };
                let slot = Slot {
                    order,
                    group: unit.group,
                };
                match values.get(&ptime_ms) {
                    Some((winner, _)) if *winner > slot => {}
                    _ => {
                        values.insert(ptime_ms, (slot, value));
                    }
                }
            }
        }
        let mut runs = Runs::new(1, widths);
        runs.read_unit = chain[0];
        let mut infos: BTreeMap<Slot, SlotInfo> = BTreeMap::new();
        for (ptime_ms, (slot, value)) in values {
            let info = match infos.get(&slot) {
                Some(info) => info,
                None => {
                    let Some(piece) = pieces[slot.group].iter().find(|p| p.order == slot.order)
                    else {
                        continue;
                    };
                    infos.entry(slot).or_insert(SlotInfo::of(piece))
                }
            };
            runs.push(0, slot, info, t, ptime_ms, value);
        }
        runs.flush();
        built.retain(|b| !chain.contains(&b.read_unit));
        built.extend(runs.built.pop().unwrap_or_default());
    }
    Ok(())
}

impl<'a> Query<'a> {
    /// 1 つで読む締める前の元（SQLite の生の値を流して集計の行に。欠測が隠しうる行は誤り）。
    async fn rows_tstore(
        &self,
        gi: usize,
        index: usize,
        piece: &Piece<'a>,
        span: (i64, i64),
        runs: &mut Runs<'_>,
    ) -> Result<(), TsQueryError> {
        let source = &self.sources[index];
        let reader = open_tstore_source(self.place, source).await?;
        let result = self
            .visit_tstore(&reader, &source.info.path, gi, piece, span, runs)
            .await;
        reader.close().await;
        result
    }

    async fn visit_tstore(
        &self,
        reader: &TsReader,
        path: &std::path::Path,
        gi: usize,
        piece: &Piece<'a>,
        span: (i64, i64),
        runs: &mut Runs<'_>,
    ) -> Result<(), TsQueryError> {
        let Some(group) = reader.group(self.group_key) else {
            return Ok(());
        };
        if i64::from(group.period_ms) != piece.period_ms {
            return Err(TsQueryError::IncompatibleFile {
                path: path.to_path_buf(),
                message: "周期が読み分けの後で変わりました".to_string(),
            });
        }
        let hiding = self.hiding_ranges(piece.order);
        let gaps = self.gaps;
        let info = SlotInfo::of(piece);
        let slot = Slot {
            order: piece.order,
            group: gi,
        };
        visit_file_rows(
            reader,
            self.group_key,
            self.tag_keys,
            span,
            self.budgets.stream,
            &mut |ptime_ms, values| {
                if let Some(&(_, _, gap)) = hiding
                    .iter()
                    .find(|(s, e, _)| *s <= ptime_ms && ptime_ms < *e)
                {
                    return Err(gaps[gap].error(ptime_ms));
                }
                for (tag, value) in values.iter().enumerate() {
                    if let Some(value) = *value {
                        runs.push(tag, slot, &info, tag, ptime_ms, value);
                    }
                }
                Ok(())
            },
        )
        .await?;
        Ok(())
    }

    /// 1 つで読む締めた元の `[start, last]`: `agg1h`・`agg1m` の行をそのまま（使う桶のある
    /// 成果物だけを開く）、欠測が隠しうる桶と元を区切った切れ目の掛かる桶だけ生の値から
    /// （隠される行があれば誤り。[`ArchivePlan`]）。読んだメタデータの周期・単位は読む前の
    /// 見込みと同じでなければ誤り。
    async fn rows_archive(
        &self,
        gi: usize,
        piece: &Piece<'a>,
        (start, last): (i64, i64),
        found: &FoundManifest,
        entry: &ArtifactEntry,
        runs: &mut Runs<'_>,
    ) -> Result<(), TsQueryError> {
        let manifest = found.checked.manifest();
        let hiding = self.hiding_ranges(piece.order);
        let plan = ArchivePlan::new(
            self.from_ms,
            self.to_ms,
            runs.widths,
            &hiding,
            (start, last),
            Cuts::of(piece, (start, last)),
        );
        // 使う桶のある成果物だけ（正時の行では 1 分の集計を開かない）。
        let mut agg_entries: Vec<(i64, ArtifactEntry)> = Vec::new();
        for (needed, kind, bucket_ms, label) in [
            (plan.use_hour, ArtifactKind::Agg1h, HOUR_MS, "1 時間"),
            (plan.use_minute, ArtifactKind::Agg1m, MINUTE_MS, "1 分"),
        ] {
            if !needed {
                continue;
            }
            let Some(agg_entry) = manifest
                .files
                .iter()
                .find(|e| e.kind == kind && e.group_key == self.group_key)
            else {
                return Err(TsQueryError::Archive {
                    path: found.dir.display_path().join(manifest.file_name()),
                    message: format!(
                        "グループ {} の {label}の集計の項目が印にありません",
                        self.group_key
                    ),
                });
            };
            agg_entries.push((bucket_ms, agg_entry.clone()));
        }

        let raw_path = found.dir.display_path().join(&entry.path);
        let dir = Arc::clone(&found.dir);
        let source = manifest.source.clone();
        let entry = entry.clone();
        let tags = self.tag_keys.to_vec();
        let budget = self.budgets.stream;
        type RawPart = (
            Result<RawVisit, banto_tarchive::RawReadError>,
            Vec<(i64, Vec<Option<f64>>)>,
            Option<(usize, i64)>,
        );
        let (agg_visits, agg_pieces, raw): (Vec<_>, _, Option<RawPart>) =
            tokio::task::spawn_blocking(move || {
                let mut agg_pieces: Vec<(usize, AggPiece)> = Vec::new();
                let mut agg_visits = Vec::new();
                for (bucket_ms, agg_entry) in &agg_entries {
                    let visit = visit_agg_tags(
                        &*dir,
                        &source,
                        agg_entry,
                        &tags,
                        &|bucket| plan.uses(*bucket_ms, bucket),
                        // 予算は両方の集計の行を合わせた数。
                        budget - agg_pieces.len(),
                        &|| false,
                        &mut |tag, piece| agg_pieces.push((tag, piece.clone())),
                    );
                    let done = matches!(visit, Ok(AggVisit::Done { .. }));
                    agg_visits.push((dir.display_path().join(&agg_entry.path), visit));
                    if !done {
                        return (agg_visits, agg_pieces, None);
                    }
                }
                agg_pieces.retain(|(_, piece)| piece.count > 0);
                if plan.raw_ranges.is_empty() {
                    return (agg_visits, agg_pieces, None);
                }
                let hidden: Cell<Option<(usize, i64)>> = Cell::new(None);
                let mut raw_rows: Vec<(i64, Vec<Option<f64>>)> = Vec::new();
                let raw_visit = visit_raw_tags(
                    &*dir,
                    &source,
                    &entry,
                    &plan.raw_ranges,
                    &tags,
                    budget,
                    &|| hidden.get().is_some(),
                    &mut |ptime_ms, values| {
                        if let Some(&(_, _, gap)) = hiding
                            .iter()
                            .find(|(s, e, _)| *s <= ptime_ms && ptime_ms < *e)
                        {
                            hidden.set(Some((gap, ptime_ms)));
                            return;
                        }
                        raw_rows.push((ptime_ms, values.to_vec()));
                    },
                );
                (
                    agg_visits,
                    agg_pieces,
                    Some((raw_visit, raw_rows, hidden.get())),
                )
            })
            .await
            .map_err(|err| TsQueryError::Storage(err.to_string()))?;

        for (agg_path, visit) in agg_visits {
            let archive_error = |message: String| TsQueryError::Archive {
                path: agg_path.clone(),
                message,
            };
            match visit.map_err(|err| archive_error(err.to_string()))? {
                AggVisit::Done { metadata } => {
                    self.check_verified(
                        piece,
                        i64::from(metadata.group.period_ms),
                        &metadata.columns,
                    )
                    .map_err(archive_error)?;
                }
                AggVisit::OverBudget => return Err(TsQueryError::TooManyValues { max: budget }),
                AggVisit::Stopped => {
                    return Err(archive_error("読み込みが止まりました".to_string()))
                }
            }
        }
        for (tag, agg) in agg_pieces {
            let unit = piece.units.get(tag).cloned().flatten();
            runs.add_piece(tag, agg, unit);
        }
        let Some((raw_visit, raw_rows, hidden)) = raw else {
            return Ok(());
        };
        if let Some((gap, ptime_ms)) = hidden {
            return Err(self.gaps[gap].error(ptime_ms));
        }
        let archive_error = |message: String| TsQueryError::Archive {
            path: raw_path.clone(),
            message,
        };
        match raw_visit.map_err(|err| archive_error(err.to_string()))? {
            RawVisit::Done { group } => {
                self.check_verified(piece, i64::from(group.period_ms), &group.columns)
                    .map_err(archive_error)?;
            }
            RawVisit::OverBudget => return Err(TsQueryError::TooManyValues { max: budget }),
            RawVisit::Stopped => return Err(archive_error("読み込みが止まりました".to_string())),
        }
        let info = SlotInfo::of(piece);
        let slot = Slot {
            order: piece.order,
            group: gi,
        };
        for (ptime_ms, values) in raw_rows {
            for (tag, value) in values.iter().enumerate() {
                if let Some(value) = *value {
                    runs.push(tag, slot, &info, tag, ptime_ms, value);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = HOUR_MS;
    const M: i64 = MINUTE_MS;

    fn row(start_ms: i64, end_ms: i64) -> RowRange {
        RowRange { start_ms, end_ms }
    }

    #[test]
    fn only_hours_with_a_boundary_inside_use_minute_buckets() {
        let whole = BucketWidths::new(0, 24 * H, &[row(0, 5 * H), row(6 * H, 24 * H)]);
        assert_eq!(whole.minute_hours, Vec::<i64>::new());
        // 24 時間の行 2 つと、間の空いた行（境 40:30・50:15）。負の時刻も下へ切る。
        let half = 30 * M;
        let widths = BucketWidths::new(
            -half,
            60 * H,
            &[
                row(-half, 24 * H - half),
                row(24 * H - half, 40 * H + half),
                row(50 * H + 15 * M, 60 * H),
            ],
        );
        assert_eq!(widths.minute_hours, [-1, 23, 40, 50]);
        assert_eq!(widths.width_at(-1), M);
        assert_eq!(widths.width_at(0), H);
        assert_eq!(widths.width_at(23 * H - 1), H);
        assert_eq!(widths.width_at(23 * H), M);
        assert_eq!(widths.width_at(24 * H - 1), M);
        assert_eq!(widths.width_at(24 * H), H);
        // i64 の端でもあふれない。
        let edge = BucketWidths::new(i64::MIN, i64::MAX, &[]);
        assert_eq!(edge.width_at(i64::MIN), M);
        assert_eq!(edge.width_at(i64::MAX), M);
        assert_eq!(edge.minute_ranges().count(), 2);
    }

    /// 窓のどの分も、1 時間の桶・1 分の桶・生の値の区間のちょうど 1 つに入る。欠測が隠しうる分は
    /// 必ず生の値。
    #[test]
    fn every_minute_is_read_exactly_once() {
        let (from, end) = (30 * M, 6 * H + 30 * M);
        let rows = [row(from, 3 * H + 30 * M), row(3 * H + 30 * M, end)];
        let widths = BucketWidths::new(from, end, &rows);
        assert_eq!(widths.minute_hours, [0, 3, 6]);
        let s = 1_000;
        for hiding in [
            vec![],
            // 1 分の時間の中、1 分 → 1 時間の境、1 時間 → 1 分の境、窓の両端、全部。
            vec![(3 * H + 29 * M + 30 * s, 3 * H + 30 * M + 30 * s, 0)],
            vec![(4 * H - 30 * s, 4 * H + 30 * s, 0)],
            vec![(3 * H - 30 * s, 3 * H + 30 * s, 0)],
            vec![(from, from + s, 0), (end - s, end, 1)],
            vec![(2 * H, 2 * H + s, 0), (2 * H + 5 * M, 5 * H, 1)],
            vec![(from, end, 0)],
        ] {
            let plan = ArchivePlan::new(
                from,
                end - 1,
                &widths,
                &hiding,
                (from, end - 1),
                Cuts::default(),
            );
            let (mut any_hour, mut any_minute) = (false, false);
            for t in (from..end).step_by(M as usize) {
                let hour = plan.uses(H, bucket_start(t, H));
                let minute = plan.uses(M, t);
                let raw = plan
                    .raw_ranges
                    .iter()
                    .filter(|(lo, hi)| *lo <= t && t < *hi)
                    .count();
                assert_eq!(
                    usize::from(hour) + usize::from(minute) + raw,
                    1,
                    "{} 分 {hiding:?} {:?}",
                    t / M,
                    plan.raw_ranges
                );
                if hiding.iter().any(|&(lo, hi, _)| lo < t + M && t < hi) {
                    assert_eq!(raw, 1);
                }
                any_hour |= hour;
                any_minute |= minute;
            }
            assert_eq!((plan.use_hour, plan.use_minute), (any_hour, any_minute));
            assert!(plan.raw_ranges.windows(2).all(|w| w[0].1 < w[1].0));
            // 窓の外（最初の行の頭の前・最後の行の終わりの後）の桶は使わない。
            assert!(!plan.uses(M, from - M) && !plan.uses(M, end));
            assert!(!plan.uses(H, 0) && !plan.uses(H, 6 * H));
        }
        // 元を途中で区切った区間: 区間の中の時刻はちょうど 1 度ずつ、区間の外の行を含む桶は使わない。
        // 切れ目は 1 分・1 時間の桶の途中と境ちょうど。
        for (lo, hi) in [
            (H + 10 * M + 20 * s, 4 * H + 5 * M + 40 * s),
            (H, 5 * H),
            (2 * H + 10 * M, 3 * H + 10 * M),
            (3 * H + 10 * M + 10 * s, 3 * H + 40 * M),
            (3 * H + 10 * M + 10 * s, 3 * H + 10 * M + 50 * s),
            (H + 10 * s, H + 20 * s),
        ] {
            let cuts = Cuts {
                start: Some(lo),
                end: Some(hi),
            };
            let plan = ArchivePlan::new(from, end - 1, &widths, &[], (lo, hi - 1), cuts);
            for t in (from..end).step_by(10 * s as usize) {
                let used = [(H, bucket_start(t, H)), (M, bucket_start(t, M))]
                    .into_iter()
                    .filter(|&(width, bucket)| plan.uses(width, bucket))
                    .inspect(|&(width, bucket)| {
                        assert!(lo <= bucket && bucket + width <= hi, "{lo} {hi} {bucket}")
                    })
                    .count();
                let raw = plan.raw_ranges.iter().filter(|r| r.0 <= t && t < r.1);
                let want = usize::from(lo <= t && t < hi);
                assert_eq!(used + raw.count(), want, "{lo} {hi} {t}");
            }
        }
        // 元が 1 時間の桶だけ・1 分の桶だけに掛かれば、もう一方は開かない。
        let plan = |span| ArchivePlan::new(from, end - 1, &widths, &[], span, Cuts::default());
        let only_hour = plan((H, 2 * H));
        assert!(only_hour.use_hour && !only_hour.use_minute);
        let only_minute = plan((3 * H + 5, 3 * H + 10));
        assert!(!only_minute.use_hour && only_minute.use_minute);
        // 正時の境では 1 分の桶は無い。
        let whole = BucketWidths::new(0, 6 * H, &[row(0, 6 * H)]);
        let plan = ArchivePlan::new(0, 6 * H - 1, &whole, &[], (0, 6 * H - 1), Cuts::default());
        assert!(plan.use_hour && !plan.use_minute && plan.raw_ranges.is_empty());
    }
}
