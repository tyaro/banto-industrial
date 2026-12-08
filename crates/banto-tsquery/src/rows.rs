//! [`crate::TsQuery::read_rows`]: 任意の行の区間で 1 時間の集計を合わせ、積算を行の境で続ける
//! 汎用の読みの口（#1232 段 2a、docs/chronogazer/report-design.md §6.1・§6.2・§6.3、
//! historian-archive-design.md §5・§6・§7）。帳票のこと（集計の種類・末尾の行・欠測の印・注記）は
//! ここに置かず、ChronoGazer の側（段 2b）が持つ（オーナー決定 2026-12-08、帳票の設計書 §10 の 14）。
//! トレンドの長い期間などにも使える形。
//!
//! ## 行の区間
//!
//! 行は `[start_ms, end_ms)` の並び（昇順・重ならない。間が空いてもよい）。長さは行ごとに違って
//! よい（ローカルの 0 時を日ごとに UTC へ変換した 23・25 時間の日）。両端は **UTC の正時**に
//! そろっていなければならず、そろわなければ [`TsQueryError::InvalidInput`] で断る（正時でない
//! ずれの地域は 1 時間の集計から作れない。1 分の集計から作る経路は後の段。帳票の設計書 §5.1 の
//! 「初版は対象外にしてもよい」）。
//!
//! ## 1 時間の集計の行を集める（窓 `[最初の行の頭, 最後の行の終わり)`）
//!
//! 元・読み分け・欠測・範囲の固定は [`crate::TsQuery::read_decimated`] の 2 段目
//! （[`crate::archive_decimate`] の `Query`）と同じ関数で決める（historian §6）。グループごとに元を
//! 集め、範囲が交わらない元は 1 つずつ、交わる元のつながりは突き合わせて、**1 つのタグ・1 つの元・
//! 1 つの桶ごとの集計の行**（`banto_tarchive::AggPiece`）にする:
//!
//! - **締めた元**（Archive）: 2 段目の `agg1h` の行をそのまま（`visit_agg_tags`、大きさと
//!   SHA-256 を先に確かめる）。欠測が隠しうる桶だけ生の値で読み（隠される行があれば誤り）、
//!   下と同じく行にする。窓の両端は正時なので端の桶は無い。
//! - **締める前の元**（Tstore）: SQLite の生の値を流して読み、同じ足し方
//!   （`banto_tarchive::AggPieceBuilder`、書き出しと同じ `Acc`）でその場で行にする。同じ元の同じ
//!   桶なので、締めた後の `agg1h` の行と同じ値になる（SQLite を消した後も同じ）。
//! - **時刻の重なる元**（同じグループ。時計の戻り・作り直したファイル）: ③b-2（補正の集計の
//!   配線）が済むまでは、重なる組を**生の値から集計し直す**（帳票の設計書 §6.1 の 2）。組の行を
//!   `read_range` と同じ規則（同じ時刻は後から書かれた元の行をまるごと）で突き合わせ、続いた
//!   同じ元・同じ桶の行ごとに 1 つの集計の行にする（行の周期・型・単位はその元のもの）。行は
//!   時刻で重ならないので、`roll_up` の重なりの拒否に当たらない。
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
//! 1 日ずつさかのぼって同じ読みで最後の値を探す（見つけたら止める）。上限の中に無ければ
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
};
use banto_tstore::{DataPlace, TsReader};

use crate::archive_decimate::{overlap_groups, AggPlan, Budgets, Piece, PieceKind, Query};
use crate::archive_raw::{
    check_gaps, find_gaps, open_tstore_source, raw_gaps, FoundManifest, Gap, LoadCache, Merged,
    Routing,
};
use crate::error::TsQueryError;
use crate::raw::visit_file_rows;
use crate::types::{RawGap, RowRange, RowTag, RowValue, TagRows};
use crate::units::SpanBuilder;
use crate::used::{window_sources, GroupUse, UsedRecorder};

/// さかのぼって前の値を探す 1 回の窓の幅。
const LOOKBACK_STEP_MS: i64 = 86_400_000;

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
struct Runs {
    current: Vec<Option<(Slot, AggPieceBuilder, Option<String>)>>,
    built: Vec<Vec<Built>>,
    read_unit: usize,
}

impl Runs {
    fn new(tag_count: usize) -> Self {
        Self {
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
        let bucket = bucket_start(ptime_ms, HOUR_MS);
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
            AggPieceBuilder::new(HOUR_MS, info.period_ms, &data_type, ptime_ms, value),
            unit,
        ));
    }

    /// 2 段目の `agg1h` の行をそのまま。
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
        let limit = ceil_to_hour(first.start_ms.saturating_sub(prev_lookback_ms));
        let mut chunk_end = first.start_ms;
        while chunk_end > limit && ring.iter().any(|&t| prevs[t].is_none()) {
            let chunk_start = chunk_end.saturating_sub(LOOKBACK_STEP_MS).max(limit);
            let window = read_window(
                place,
                root,
                loads,
                used,
                group_keys,
                &ring_keys,
                chunk_start,
                chunk_end,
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
            while i < built.len() && built[i].piece.bucket_start_ms < row.start_ms {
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

fn check_input(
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
        if row.start_ms.rem_euclid(HOUR_MS) != 0 || row.end_ms.rem_euclid(HOUR_MS) != 0 {
            return invalid(format!(
                "行の区間 [{}, {}) が UTC の正時にそろっていません（正時でないずれの区間は 1 時間の集計から作れません）",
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

fn ceil_to_hour(t: i64) -> i64 {
    let floor = t.div_euclid(HOUR_MS) * HOUR_MS;
    if floor == t {
        t
    } else {
        floor.saturating_add(HOUR_MS)
    }
}

/// 窓 `[from_ms, to_ms)`（どちらも正時）の、タグごとの 1 時間の集計の行（モジュール冒頭）。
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
    budgets: Budgets,
) -> Result<WindowRead, TsQueryError> {
    let to_ms = end_ms - 1;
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

    let mut runs = Runs::new(tag_keys.len());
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
            match group.as_slice() {
                [piece] => match &piece.kind {
                    PieceKind::Tstore(index) => {
                        query
                            .rows_tstore(gi, *index, piece, (lo, hi), &mut runs)
                            .await?
                    }
                    PieceKind::Archive { found, entry } => {
                        query
                            .rows_archive(gi, piece, (lo, hi), found, entry, &mut runs)
                            .await?
                    }
                },
                _ => {
                    let merged = query
                        .merge_unit(&units[runs.read_unit], &spans, tag_keys.len())
                        .await?;
                    for (ptime_ms, (order, values)) in merged {
                        let Some(piece) = group.iter().find(|p| p.order == order) else {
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
            runs.flush();
        }
    }

    let mut per_tag = runs.built;
    for (t, built) in per_tag.iter_mut().enumerate() {
        resolve_cross_group(&queries, &pieces, &units, t, built).await?;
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
            let merged = one.merge_unit(unit, &spans, 1).await?;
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
        let mut runs = Runs::new(1);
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
    /// 読みの単位の元を突き合わせた行（`read_range` と同じ規則。予算は重なる組の値の数）。
    async fn merge_unit(
        &self,
        unit: &ReadUnit,
        spans: &[Option<(i64, i64)>],
        tag_count: usize,
    ) -> Result<Merged, TsQueryError> {
        let mut orders = unit.orders.clone();
        orders.sort_unstable();
        let max_rows = self.budgets.overlap / tag_count.max(1);
        let merged = match self.merge(orders, unit.lo, unit.hi, max_rows, spans).await {
            Err(TsQueryError::TooManyRows { .. }) => {
                return Err(TsQueryError::TooManyValues {
                    max: self.budgets.overlap,
                })
            }
            other => other?,
        };
        check_gaps(self.gaps, &merged)?;
        Ok(merged)
    }

    /// 1 つで読む締める前の元（SQLite の生の値を流して集計の行に。欠測が隠しうる行は誤り）。
    async fn rows_tstore(
        &self,
        gi: usize,
        index: usize,
        piece: &Piece<'a>,
        span: (i64, i64),
        runs: &mut Runs,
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
        runs: &mut Runs,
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

    /// 1 つで読む締めた元: `agg1h` の行をそのまま、欠測が隠しうる桶だけ生の値から（隠される行が
    /// あれば誤り）。読んだメタデータの周期・単位は読む前の見込みと同じでなければ誤り。
    async fn rows_archive(
        &self,
        gi: usize,
        piece: &Piece<'a>,
        (start, last): (i64, i64),
        found: &FoundManifest,
        entry: &ArtifactEntry,
        runs: &mut Runs,
    ) -> Result<(), TsQueryError> {
        let manifest = found.checked.manifest();
        let hiding = self.hiding_ranges(piece.order);
        let Some(agg_entry) = manifest
            .files
            .iter()
            .find(|e| e.kind == ArtifactKind::Agg1h && e.group_key == self.group_key)
            .cloned()
        else {
            return Err(TsQueryError::Archive {
                path: found.dir.display_path().join(manifest.file_name()),
                message: format!(
                    "グループ {} の 1 時間の集計の項目が印にありません",
                    self.group_key
                ),
            });
        };
        let plan = AggPlan::new(self.from_ms, self.to_ms, HOUR_MS, &hiding);
        let raw_ranges = plan.raw_ranges(start, i128::from(last) + 1);
        let use_agg = plan.uses_any(start, last);

        let agg_path = found.dir.display_path().join(&agg_entry.path);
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
        let (agg_visit, agg_pieces, raw): (_, _, Option<RawPart>) =
            tokio::task::spawn_blocking(move || {
                let mut agg_pieces: Vec<(usize, AggPiece)> = Vec::new();
                let agg_visit = use_agg.then(|| {
                    visit_agg_tags(
                        &*dir,
                        &source,
                        &agg_entry,
                        &tags,
                        &|bucket| plan.uses(bucket),
                        budget,
                        &|| false,
                        &mut |tag, piece| {
                            if piece.count > 0 {
                                agg_pieces.push((tag, piece.clone()));
                            }
                        },
                    )
                });
                let agg_done = agg_visit
                    .as_ref()
                    .is_none_or(|v| matches!(v, Ok(AggVisit::Done { .. })));
                if !agg_done || raw_ranges.is_empty() {
                    return (agg_visit, agg_pieces, None);
                }
                let hidden: Cell<Option<(usize, i64)>> = Cell::new(None);
                let mut raw_rows: Vec<(i64, Vec<Option<f64>>)> = Vec::new();
                let raw_visit = visit_raw_tags(
                    &*dir,
                    &source,
                    &entry,
                    &raw_ranges,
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
                    agg_visit,
                    agg_pieces,
                    Some((raw_visit, raw_rows, hidden.get())),
                )
            })
            .await
            .map_err(|err| TsQueryError::Storage(err.to_string()))?;

        if let Some(visit) = agg_visit {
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
