//! 集計の読み出しの合わせ方（設計書 §5 の段 2b ③a、#1306）。
//!
//! [`crate::aggregate`] が tstore のファイル × グループごとに書いた 1 分・1 時間の集計の行を、
//! **区間・ファイル・グループをまたいで合わせ**、記録計の設定の積算（率・リングカウンタ）を
//! 当てる純関数 [`roll_up`]。I/O は持たない: Parquet を読み、ファイルのメタデータ（周期・型）と
//! 行を [`AggPiece`] に写し、読む範囲の前の値（[`PrevValue`]）をファイルをさかのぼって探すのは
//! 呼ぶ側（段 2b ③b、[`crate::agg_read`]）。渡すのは**1 つのタグ**の分だけ。
//!
//! ## 出す区間（規則 1）
//!
//! - 区間の頭は `floor((t − offset) / width) × width + offset`（[`rollup_bucket_start`]、
//!   切り捨ては `div_euclid`）。日本の日で切るなら `offset_ms = −9 h`（UTC の 15:00 が頭）。
//! - `width_ms` は正。集計の行の区間 `[bucket_start_ms, bucket_start_ms + bucket_ms)` は、出す区間の
//!   1 つに**まるごと**入らなければならない。区間の幅・ずらしが行の幅の倍数である必要はない
//!   （08:30 始まりの 24 時間の区間に、境をまたがない 1 時間の行と境の時間の 1 分の行を混ぜて
//!   渡せる。#1628）。`bucket_ms` は正で、`bucket_start_ms` は `bucket_ms` の格子（UTC の epoch、
//!   [`crate::bucket_start`]）にそろう。合わなければ [`RollupError::Misaligned`]。
//! - `from_ms`・`to_ms` も出す区間の頭にそろっていなければならない（`from ≦ to`）。使うのは
//!   `bucket_start_ms` が `[from, to)` に入る行だけ。範囲の外の行は使わず確かめもしない（境目の
//!   差は前の値 [`PrevValue`] で受ける）が、`from` をまたぐ行は黙って捨てずに
//!   [`RollupError::Misaligned`]（範囲の中の値が落ちるため）。
//! - 行の無い区間は**行を出さない**（0 の行を作らない）。出す行は区間の昇順。
//!
//! ## 基本の合わせ方（規則 2）
//!
//! 区間に入る全部の行について、`count` は和、`min`・`max` は最小・最大、平均は
//! `Σsum / Σcount`（件数の平均。時間で重み付けしない、オーナー決定）、最初は `first_ptime` の
//! 一番小さい行、最後は `last_ptime` の一番大きい行。**有効な時間** `valid_ms` は
//! `Σ count × period_ms`（サンプル基準。NULL・行の無い時刻は数えていないので、何も埋めない）。
//!
//! ## 鎖と継ぎ目（規則 3）
//!
//! - 使う行を全部（区間をまたいで）`(first_ptime, last_ptime)` の順に並べる。隣どうしが時刻で
//!   重なる（後の `first_ptime` ≦ 前の `last_ptime`）なら [`RollupError::Overlap`]。重なりは
//!   読み分け（設計書 §6・§7 の補正の集計）で先に解いておく約束で、ここでは二重に数えない。
//! - **継ぎ目**は、前の行の `last_value` → 次の行の `first_value` の組。最初の行の前は
//!   [`PrevValue`]（渡されたとき。時刻が最初の行の `first_ptime` より前でなければ
//!   [`RollupError::PrevNotBefore`]）。
//! - 継ぎ目は**後の行の区間**に載せる。前の行が前の区間・別のファイル・長い欠測の前に
//!   あってもそう（「欠測をまたぐ差は戻った区間へ」、設計書 §5 の段 2b の規則）。
//!
//! ## bool（規則 4）
//!
//! 行の `data_type` が [`crate::is_bool_data_type`] の行が bool。`on_ms` = bool の行の
//! `Σ ones × period_ms`、`transitions` = 行の中の切り替わりの和 + 両側が bool の継ぎ目のうち
//! `(前 ≠ 0) ≠ (後 ≠ 0)` の数。区間に bool の行が無ければどちらも `None`。
//!
//! ## 積算は数値の行にだけ当てる（規則 5）
//!
//! 数値の行は bool でも string（[`STRING_DATA_TYPE`]）でもない行（[`is_numeric_data_type`]）。
//! 判断は**行ごとに、その行が持つ `data_type`**（書いた時の型）で行い、タグの今の型は見ない。
//! 型の履歴がファイルごとに違っても、合わない行には当てない（ChronoGazer の
//! `tag_integration::effective_for` と同じ考え）。
//!
//! - [`Integration::Rate`]: `integral = Σ sum × period_ms ÷ unit_ms`（数値の行）。
//! - [`Integration::RingCounter`]: `counter_delta = Σ (rise + falls × R − fall_sum)`（数値の行）に、
//!   両側が数値の継ぎ目の `d = 後 − 前` を足す（`d < 0` なら `d + R`。一周は高々 1 回）。片側でも
//!   数値でない継ぎ目は飛ばす（型が替わった所で、値どうしを比べられない）。
//! - [`Integration::None`]: どちらも `None`。
//! - 区間に数値の行が無ければ `None`。**当てられないときに 0 を出さない**（いつも `None`）。
//! - `unit_ms > 0`、`ring_size` は有限で正でなければ [`RollupError::InvalidIntegration`]。
//!
//! ## 有限でない値（規則 6）
//!
//! 出す浮動小数（`min`・`max`・`mean`・最初と最後の値・`integral`・`counter_delta`）のどれかが
//! 有限でなければ（ファイルをまたぐ和のあふれなど）[`RollupError::NonFinite`] で断る
//! （オーナーの注意 #1432: ファイルをまたぐ和も有限でない値を返さない）。

use crate::aggregate::is_bool_data_type;

/// string の `data_type`（banto-tags の `STRING_DATA_TYPE` と同じ語。この crate は banto-tags に
/// 依存しないので写しを持つ）。
pub const STRING_DATA_TYPE: &str = "string";

/// 積算を当てる数値の型か（bool でも string でもない）。
pub fn is_numeric_data_type(data_type: &str) -> bool {
    !is_bool_data_type(data_type) && data_type != STRING_DATA_TYPE
}

/// 1 つのタグの、1 つのファイル・グループの集計の 1 行（Parquet の行と、そのファイルの
/// メタデータの周期・型）。
#[derive(Debug, Clone, PartialEq)]
pub struct AggPiece {
    /// 行の区間の頭（UTC の epoch ms）。
    pub bucket_start_ms: i64,
    /// 行の区間の幅（1 分・1 時間など）。
    pub bucket_ms: i64,
    /// グループの収集の周期（1 件が表す時間）。
    pub period_ms: u32,
    /// 書いた時の列の型（ファイルのメタデータ）。
    pub data_type: String,
    pub count: u64,
    pub min: f64,
    pub max: f64,
    pub sum: f64,
    pub first_ptime_ms: i64,
    pub first_value: f64,
    pub last_ptime_ms: i64,
    pub last_value: f64,
    /// bool の列だけ。
    pub ones: Option<u64>,
    /// bool の列だけ。
    pub transitions: Option<u64>,
    /// bool でない列だけ。
    pub rise: Option<f64>,
    /// bool でない列だけ。
    pub falls: Option<u64>,
    /// bool でない列だけ。
    pub fall_sum: Option<f64>,
}

/// 記録計の設定の積算（ChronoGazer の `EffectiveIntegration` を呼ぶ側が写す）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Integration {
    None,
    /// 率で積算。`unit_ms` は率の時間の単位（毎秒 1000・毎分 60000・毎時 3600000）。
    Rate {
        unit_ms: i64,
    },
    /// リングカウンタ。`ring_size` は一周の大きさ（記録された値の単位）。
    RingCounter {
        ring_size: f64,
    },
}

/// 読む範囲の前の、同じタグの最後の値（呼ぶ側がファイルをさかのぼって探す。段 2b ③b）。
#[derive(Debug, Clone, PartialEq)]
pub struct PrevValue {
    pub ptime_ms: i64,
    pub value: f64,
    /// その値を書いた時の型。
    pub data_type: String,
}

/// 合わせ方の指定。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RollupSpec {
    /// 出す区間の幅（ms）。
    pub width_ms: i64,
    /// 区間の頭のずらし（ms。日本の日なら −9 h）。
    pub offset_ms: i64,
    /// 読む範囲の始め（出す区間の頭にそろえる。含む）。
    pub from_ms: i64,
    /// 読む範囲の終わり（出す区間の頭にそろえる。含まない）。
    pub to_ms: i64,
    pub integration: Integration,
}

/// 合わせた 1 区間（モジュール冒頭の規則）。
#[derive(Debug, Clone, PartialEq)]
pub struct RolledBucket {
    pub bucket_start_ms: i64,
    pub count: u64,
    pub min: f64,
    pub max: f64,
    /// `Σsum / Σcount`。
    pub mean: f64,
    pub first_ptime_ms: i64,
    pub first_value: f64,
    pub last_ptime_ms: i64,
    pub last_value: f64,
    /// `Σ count × period_ms`。
    pub valid_ms: i64,
    /// bool の行だけの有効な時間（`Σ count × period_ms`。`on_ms` が覆う時間）。
    pub bool_valid_ms: i64,
    /// 数値の行だけの有効な時間（平均・積算が覆う時間）。
    pub numeric_valid_ms: i64,
    /// 数値の行だけの平均（`Σsum / Σcount`）。数値の行が無ければ `None`。
    pub numeric_mean: Option<f64>,
    /// bool の行が無ければ `None`。
    pub on_ms: Option<i64>,
    /// bool の行が無ければ `None`。
    pub transitions: Option<u64>,
    /// 率の積算。当てられなければ `None`。
    pub integral: Option<f64>,
    /// リングカウンタの差分。当てられなければ `None`。
    pub counter_delta: Option<f64>,
}

/// 合わせられない入力。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RollupError {
    /// 区間の幅・ずらし・範囲・行の区間がそろわない（規則 1）。
    #[error("区間がそろいません: {0}")]
    Misaligned(String),
    /// 積算の設定が正しくない（`unit_ms ≦ 0`、`ring_size` が有限で正でない）。
    #[error("積算の設定が正しくありません: {0}")]
    InvalidIntegration(String),
    /// 行どうしの時刻が重なる（読み分けで先に解く約束。規則 3）。
    #[error("集計の行の時刻が重なります: 前の最後 {earlier_last_ptime_ms}、後の最初 {later_first_ptime_ms}")]
    Overlap {
        earlier_last_ptime_ms: i64,
        later_first_ptime_ms: i64,
    },
    /// 前の値が最初の行より前でない。
    #[error("前の値の時刻 {prev_ptime_ms} が最初の行の {first_ptime_ms} より前ではありません")]
    PrevNotBefore {
        prev_ptime_ms: i64,
        first_ptime_ms: i64,
    },
    /// 行そのものが約束に合わない（件数 0、最初が最後より後、要る列が無い）。
    #[error("区間 {bucket_start_ms} の集計の行が正しくありません: {reason}")]
    InvalidPiece {
        bucket_start_ms: i64,
        reason: String,
    },
    /// 出す値が有限でない（和のあふれなど。規則 6）。
    #[error("区間 {bucket_start_ms} の合わせた値が有限ではありません")]
    NonFinite { bucket_start_ms: i64 },
}

/// `t` の入る出す区間の頭（`floor((t − offset) / width) × width + offset`）。`width_ms` は正。
pub fn rollup_bucket_start(t_ms: i64, width_ms: i64, offset_ms: i64) -> i64 {
    let shifted = i128::from(t_ms) - i128::from(offset_ms);
    let start =
        shifted.div_euclid(i128::from(width_ms)) * i128::from(width_ms) + i128::from(offset_ms);
    // 頭は t 以下で t − width より大きいので、i64 に収まらないのは t が下限の近くのときだけ。
    i64::try_from(start).unwrap_or(i64::MIN)
}

/// 区間ごとに足していく値。
struct Acc {
    bucket_start_ms: i64,
    count: u64,
    min: f64,
    max: f64,
    sum: f64,
    first: (i64, f64),
    last: (i64, f64),
    valid_ms: i64,
    bool_valid_ms: i64,
    numeric_valid_ms: i64,
    numeric_count: u64,
    numeric_sum: f64,
    on_ms: Option<i64>,
    transitions: Option<u64>,
    integral: Option<f64>,
    counter_delta: Option<f64>,
}

impl Acc {
    fn new(bucket_start_ms: i64) -> Self {
        Self {
            bucket_start_ms,
            count: 0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            sum: 0.0,
            first: (i64::MAX, 0.0),
            last: (i64::MIN, 0.0),
            valid_ms: 0,
            bool_valid_ms: 0,
            numeric_valid_ms: 0,
            numeric_count: 0,
            numeric_sum: 0.0,
            on_ms: None,
            transitions: None,
            integral: None,
            counter_delta: None,
        }
    }

    fn finish(self) -> Result<RolledBucket, RollupError> {
        let mean = self.sum / self.count as f64;
        let numeric_mean =
            (self.numeric_count > 0).then(|| self.numeric_sum / self.numeric_count as f64);
        let floats = [
            numeric_mean,
            Some(self.min),
            Some(self.max),
            Some(mean),
            Some(self.first.1),
            Some(self.last.1),
            self.integral,
            self.counter_delta,
        ];
        if floats.iter().flatten().any(|v| !v.is_finite()) {
            return Err(RollupError::NonFinite {
                bucket_start_ms: self.bucket_start_ms,
            });
        }
        Ok(RolledBucket {
            bucket_start_ms: self.bucket_start_ms,
            count: self.count,
            min: self.min,
            max: self.max,
            mean,
            first_ptime_ms: self.first.0,
            first_value: self.first.1,
            last_ptime_ms: self.last.0,
            last_value: self.last.1,
            valid_ms: self.valid_ms,
            bool_valid_ms: self.bool_valid_ms,
            numeric_valid_ms: self.numeric_valid_ms,
            numeric_mean,
            on_ms: self.on_ms,
            transitions: self.transitions,
            integral: self.integral,
            counter_delta: self.counter_delta,
        })
    }
}

fn validate_spec(spec: &RollupSpec) -> Result<(), RollupError> {
    if spec.width_ms <= 0 {
        return Err(RollupError::Misaligned(format!(
            "区間の幅 {} が正ではありません",
            spec.width_ms
        )));
    }
    for (name, t) in [("from", spec.from_ms), ("to", spec.to_ms)] {
        if rollup_bucket_start(t, spec.width_ms, spec.offset_ms) != t {
            return Err(RollupError::Misaligned(format!(
                "{name} = {t} が区間の頭にそろっていません"
            )));
        }
    }
    if spec.from_ms > spec.to_ms {
        return Err(RollupError::Misaligned(format!(
            "from = {} が to = {} より後です",
            spec.from_ms, spec.to_ms
        )));
    }
    match spec.integration {
        Integration::None => {}
        Integration::Rate { unit_ms } if unit_ms <= 0 => {
            return Err(RollupError::InvalidIntegration(format!(
                "率の時間の単位 {unit_ms} が正ではありません"
            )));
        }
        Integration::Rate { .. } => {}
        Integration::RingCounter { ring_size } if !(ring_size.is_finite() && ring_size > 0.0) => {
            return Err(RollupError::InvalidIntegration(format!(
                "一周の大きさ {ring_size} が有限で正ではありません"
            )));
        }
        Integration::RingCounter { .. } => {}
    }
    Ok(())
}

fn validate_piece(piece: &AggPiece, spec: &RollupSpec) -> Result<(), RollupError> {
    let b = piece.bucket_ms;
    if b <= 0 {
        return Err(RollupError::Misaligned(format!(
            "行の幅 {b} が正ではありません"
        )));
    }
    if piece.bucket_start_ms.rem_euclid(b) != 0 {
        return Err(RollupError::Misaligned(format!(
            "行の頭 {} が行の幅 {b} の格子にそろっていません",
            piece.bucket_start_ms
        )));
    }
    let start = rollup_bucket_start(piece.bucket_start_ms, spec.width_ms, spec.offset_ms);
    let end = rollup_bucket_start(
        piece.bucket_start_ms.saturating_add(b - 1),
        spec.width_ms,
        spec.offset_ms,
    );
    if start != end {
        return Err(RollupError::Misaligned(format!(
            "行の区間 {}（幅 {b}）が出す区間の 1 つに入りません",
            piece.bucket_start_ms
        )));
    }
    let invalid = |reason: &str| RollupError::InvalidPiece {
        bucket_start_ms: piece.bucket_start_ms,
        reason: reason.to_string(),
    };
    if piece.count == 0 {
        return Err(invalid("件数が 0 です"));
    }
    if piece.first_ptime_ms > piece.last_ptime_ms {
        return Err(invalid("最初の時刻が最後の時刻より後です"));
    }
    if is_bool_data_type(&piece.data_type) && (piece.ones.is_none() || piece.transitions.is_none())
    {
        return Err(invalid("bool の行に ones・transitions がありません"));
    }
    if matches!(spec.integration, Integration::RingCounter { .. })
        && is_numeric_data_type(&piece.data_type)
        && (piece.rise.is_none() || piece.falls.is_none() || piece.fall_sum.is_none())
    {
        return Err(invalid("数値の行に rise・falls・fall_sum がありません"));
    }
    Ok(())
}

/// 1 つのタグの集計の行を、区間・ファイル・グループをまたいで合わせ、積算を当てる
/// （モジュール冒頭の規則 1〜6）。
pub fn roll_up(
    pieces: &[AggPiece],
    prev: Option<&PrevValue>,
    spec: &RollupSpec,
) -> Result<Vec<RolledBucket>, RollupError> {
    validate_spec(spec)?;
    // 範囲の始めをまたぐ行は、頭が範囲の外でも中の値を持ちうるので断る（終わりをまたぐ行は
    // 下の `validate_piece` が断る）。
    if let Some(piece) = pieces.iter().find(|p| {
        spec.from_ms < spec.to_ms
            && p.bucket_start_ms < spec.from_ms
            && i128::from(p.bucket_start_ms) + i128::from(p.bucket_ms) > i128::from(spec.from_ms)
    }) {
        return Err(RollupError::Misaligned(format!(
            "行の区間 {}（幅 {}）が範囲の始め {} をまたいでいます",
            piece.bucket_start_ms, piece.bucket_ms, spec.from_ms
        )));
    }
    // 範囲の外の行は使わず、確かめもしない（幅の合わない行があっても正しい問い合わせを断らない）。
    let mut used: Vec<&AggPiece> = pieces
        .iter()
        .filter(|p| p.bucket_start_ms >= spec.from_ms && p.bucket_start_ms < spec.to_ms)
        .collect();
    for piece in &used {
        validate_piece(piece, spec)?;
    }
    used.sort_by_key(|p| (p.first_ptime_ms, p.last_ptime_ms));
    for pair in used.windows(2) {
        if pair[1].first_ptime_ms <= pair[0].last_ptime_ms {
            return Err(RollupError::Overlap {
                earlier_last_ptime_ms: pair[0].last_ptime_ms,
                later_first_ptime_ms: pair[1].first_ptime_ms,
            });
        }
    }
    if let (Some(prev), Some(first)) = (prev, used.first()) {
        if prev.ptime_ms >= first.first_ptime_ms {
            return Err(RollupError::PrevNotBefore {
                prev_ptime_ms: prev.ptime_ms,
                first_ptime_ms: first.first_ptime_ms,
            });
        }
    }

    // 出す区間の頭の順に並べた足し場。行は時刻の順に来るが、区間の順とは限らない
    // （重ならない行は区間の順にも並ぶが、念のため頭で探す）。
    let mut accs: std::collections::BTreeMap<i64, Acc> = std::collections::BTreeMap::new();
    let mut before: Option<(f64, &str)> = prev.map(|p| (p.value, p.data_type.as_str()));
    for piece in used {
        let head = rollup_bucket_start(piece.bucket_start_ms, spec.width_ms, spec.offset_ms);
        let acc = accs.entry(head).or_insert_with(|| Acc::new(head));
        let is_bool = is_bool_data_type(&piece.data_type);
        let is_numeric = is_numeric_data_type(&piece.data_type);
        let period = i64::from(piece.period_ms);

        // 規則 2: 基本の合わせ方。
        acc.count = acc.count.saturating_add(piece.count);
        acc.min = acc.min.min(piece.min);
        acc.max = acc.max.max(piece.max);
        acc.sum += piece.sum;
        if piece.first_ptime_ms < acc.first.0 {
            acc.first = (piece.first_ptime_ms, piece.first_value);
        }
        if piece.last_ptime_ms > acc.last.0 {
            acc.last = (piece.last_ptime_ms, piece.last_value);
        }
        let piece_ms = i64::try_from(piece.count)
            .unwrap_or(i64::MAX)
            .saturating_mul(period);
        acc.valid_ms = acc.valid_ms.saturating_add(piece_ms);
        if is_bool {
            acc.bool_valid_ms = acc.bool_valid_ms.saturating_add(piece_ms);
        }
        if is_numeric {
            acc.numeric_valid_ms = acc.numeric_valid_ms.saturating_add(piece_ms);
            acc.numeric_count = acc.numeric_count.saturating_add(piece.count);
            acc.numeric_sum += piece.sum;
        }

        // 規則 4: bool（継ぎ目は両側が bool のときだけ）。
        if is_bool {
            let ones = piece.ones.unwrap_or_default();
            let on = i64::try_from(ones)
                .unwrap_or(i64::MAX)
                .saturating_mul(period);
            acc.on_ms = Some(acc.on_ms.unwrap_or(0).saturating_add(on));
            let mut t = piece.transitions.unwrap_or_default();
            if let Some((v, ty)) = before {
                if is_bool_data_type(ty) && (v != 0.0) != (piece.first_value != 0.0) {
                    t += 1;
                }
            }
            acc.transitions = Some(acc.transitions.unwrap_or(0).saturating_add(t));
        }

        // 規則 5: 積算は数値の行にだけ。
        if is_numeric {
            match spec.integration {
                Integration::None => {}
                Integration::Rate { unit_ms } => {
                    // 途中の掛け算であふれないよう、周期 ÷ 単位を先に求める。
                    let factor = f64::from(piece.period_ms) / unit_ms as f64;
                    let v = piece.sum * factor;
                    acc.integral = Some(acc.integral.unwrap_or(0.0) + v);
                }
                Integration::RingCounter { ring_size } => {
                    // 途中の掛け算であふれないよう、減った分の平均で一周の残りを求めてから回数を掛ける。
                    let falls = piece.falls.unwrap_or_default();
                    let wrap = if falls == 0 {
                        0.0
                    } else {
                        let n = falls as f64;
                        n * (ring_size - piece.fall_sum.unwrap_or_default() / n)
                    };
                    let mut v = piece.rise.unwrap_or_default() + wrap;
                    if let Some((a, ty)) = before {
                        if is_numeric_data_type(ty) {
                            let d = piece.first_value - a;
                            v += if d < 0.0 { d + ring_size } else { d };
                        }
                    }
                    acc.counter_delta = Some(acc.counter_delta.unwrap_or(0.0) + v);
                }
            }
        }

        before = Some((piece.last_value, piece.data_type.as_str()));
    }

    accs.into_values().map(Acc::finish).collect()
}

#[cfg(test)]
mod tests;
