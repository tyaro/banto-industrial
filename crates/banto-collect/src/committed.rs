//! SCADA 正本の一断面を帳票用の未公開領域へ転記する。収集や公開は行わない。
use banto_tstore::{
    staged::{self, StagedRow},
    LocalDate, StoreConfig, TstoreError,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};
use Error::Invalid;

mod parts;
pub use parts::{day_part_dir, reopen_sealed_parts, verify_sealed_parts, DayPart};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ValueType {
    Number,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Real,
    Computed,
    Internal,
    Db,
    Simulation,
    DerivedSimulation,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Good,
    Bad,
    Stale,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    Bad,
    Stale,
    UnknownQuality,
    SimulationExcluded,
    UnknownSource,
    SourceUnavailable,
    Unresolved,
    IdentityPending,
    MissingValue,
    NonFinite,
    TypeMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Number(f64),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceEpoch {
    pub hub_instance_id: String,
    pub run_id: Option<u64>,
    pub catalog_revision: u64,
    pub sdk_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mapping {
    pub series_id: String,
    pub segment_id: String,
    pub hub_instance_id: String,
    pub incarnation_id: String,
    pub external_name: String,
    pub source: Source,
    pub value_type: ValueType,
    pub period_ms: u32,
    pub unit: Option<String>,
    pub group_key: String,
    pub tag_key: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub series_id: String,
    pub segment_id: String,
    pub session_id: String,
    pub sequence: u64,
    pub commit_version: u64,
    pub clock_epoch: String,
    pub sample_time_ms: i64,
    pub ingested_at_ms: i64,
    pub source_time_ms: Option<i64>,
    pub source_epoch: Option<SourceEpoch>,
    pub quality: Option<Quality>,
    pub source: Option<Source>,
    pub value: Option<Value>,
    pub reason: Option<Reason>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub series_id: String,
    pub segment_id: String,
    pub session_id: String,
    pub gap_id: String,
    pub commit_version: u64,
    pub clock_epoch: String,
    pub from_ms: i64,
    pub to_ms: i64,
    pub observed_at_ms: i64,
    pub reason: String,
}

/// 正本の固定メンバーのうちこの断面へ転記する対象。観測が一件もない対象も含める。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMember {
    pub session_id: String,
    pub series_id: String,
    pub segment_id: String,
}

/// 正本上のセッション区間（UTC ミリ秒、終了は含まない）。開始は周期の起点なので
/// 日境界で切らない。終了は翌日 0 時で切ってもよい。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionWindow {
    pub session_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

/// 時間範囲は開始を含み終了を含まない UTC ミリ秒。unknown_coverage は範囲を
/// 確定できない系列 ID。未公開で保存するが締め可能とはみなさない。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Day {
    pub deployment_id: String,
    pub store_id: String,
    pub plan_id: String,
    pub plan_version: u64,
    pub mapping_version: u64,
    pub owner_generation: u64,
    pub commit_limit: u64,
    pub utc_offset_ms: i64,
    pub from_ms: i64,
    pub to_ms: i64,
    pub mappings: Vec<Mapping>,
    pub session_members: Vec<SessionMember>,
    pub observations: Vec<Observation>,
    pub gaps: Vec<Gap>,
    pub unknown_coverage: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("確定分の取り込みを拒否しました: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Storage(#[from] TstoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// 付随記録の形式。対応表や記録計画の版とは独立。
const FORMAT: u8 = 2;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence<T> {
    version: u8,
    day: T,
}

fn blank(s: &str) -> bool {
    s.trim().is_empty() || s.chars().any(char::is_control)
}

fn check_period(date: LocalDate, day: &Day) -> Result<(), Error> {
    // 加算前に検査。to_ms は翌日の 0 時ちょうどでもよい。
    let offset = day.utc_offset_ms;
    let belongs = |t: i64| {
        t.checked_add(offset)
            .is_some_and(|local| LocalDate::from_epoch_ms(local, 0) == date)
    };
    if !(1..=9999).contains(&date.year)
        || offset.unsigned_abs() > 14 * 3_600_000
        || day.from_ms >= day.to_ms
        || !belongs(day.from_ms)
        || !belongs(day.to_ms - 1)
    {
        return Err(Invalid("転記範囲が指定した日付に収まりません"));
    }
    if blank(&day.deployment_id)
        || blank(&day.store_id)
        || blank(&day.plan_id)
        || day.plan_version == 0
        || day.mappings.is_empty()
    {
        return Err(Invalid("配置・記録元・記録計画と版・対応表が必要です"));
    }
    Ok(())
}

struct Column<'a> {
    mapping: &'a Mapping,
    group: usize,
    index: usize,
}
type Columns<'a> = HashMap<(&'a str, &'a str), Column<'a>>;

#[derive(Default)]
struct Identities<'a> {
    series: HashMap<&'a str, (&'a str, &'a str)>,
    incarnations: HashMap<(&'a str, &'a str), &'a str>,
}

impl<'a> Identities<'a> {
    fn check(&mut self, m: &'a Mapping) -> Result<(), Error> {
        let identity = (m.hub_instance_id.as_str(), m.incarnation_id.as_str());
        let series = m.series_id.as_str();
        if self
            .series
            .insert(series, identity)
            .is_some_and(|old| old != identity)
            || self
                .incarnations
                .insert(identity, series)
                .is_some_and(|old| old != series)
        {
            return Err(Invalid("系列と記録元の識別情報の対応が一意ではありません"));
        }
        Ok(())
    }
}

fn columns<'a>(day: &'a Day, config: &StoreConfig) -> Result<Columns<'a>, Error> {
    let mut positions = HashMap::new();
    for (g, group) in config.groups.iter().enumerate() {
        for (i, tag) in group.tags.iter().enumerate() {
            positions.insert((&group.key, &tag.key), (g, i));
        }
    }
    let mut result = HashMap::new();
    let mut identities = Identities::default();
    let mut used = HashMap::new();
    for m in &day.mappings {
        let &(group, index) = positions
            .get(&(&m.group_key, &m.tag_key))
            .ok_or(Invalid("対応する転記先の列がありません"))?;
        let g = &config.groups[group];
        let tag = &g.tags[index];
        let expected = match m.value_type {
            ValueType::Number => "f64",
            ValueType::Bool => "bit",
        };
        if [
            &m.series_id,
            &m.segment_id,
            &m.hub_instance_id,
            &m.incarnation_id,
            &m.external_name,
        ]
        .iter()
        .any(|v| blank(v))
            || g.period_ms != m.period_ms
            || tag.unit != m.unit
            || tag.data_type != expected
        {
            return Err(Invalid("系列の識別情報、型、単位または周期が不正です"));
        }
        // 同名の再作成も別系列とする。区間が替わっても同一の列に別系列を混ぜない。
        identities.check(m)?;
        if used
            .insert((group, index), &m.series_id)
            .is_some_and(|previous| previous != &m.series_id)
            || result
                .insert(
                    (m.series_id.as_str(), m.segment_id.as_str()),
                    Column {
                        mapping: m,
                        group,
                        index,
                    },
                )
                .is_some()
        {
            return Err(Invalid("系列・区間と列の対応が一意ではありません"));
        }
    }
    if used.len() != positions.len()
        || day
            .unknown_coverage
            .iter()
            .any(|id| !identities.series.contains_key(id.as_str()))
    {
        return Err(Invalid("対応のない列または不明な欠測系列があります"));
    }
    Ok(result)
}

#[derive(Default)]
struct Sessions<'a> {
    clocks: HashMap<&'a str, &'a str>,
    members: HashMap<&'a str, HashMap<&'a str, &'a str>>,
}

impl<'a> Sessions<'a> {
    fn new(day: &'a Day, columns: &Columns<'_>) -> Result<Self, Error> {
        let mut sessions = Self::default();
        for m in &day.session_members {
            if blank(&m.session_id)
                || !columns.contains_key(&(m.series_id.as_str(), m.segment_id.as_str()))
                || sessions
                    .members
                    .entry(&m.session_id)
                    .or_default()
                    .insert(&m.series_id, &m.segment_id)
                    .is_some()
            {
                return Err(Invalid(
                    "転記対象のセッション・系列・区間が不正または重複しています",
                ));
            }
        }
        Ok(sessions)
    }

    fn check(
        &mut self,
        session: &'a str,
        clock: &'a str,
        series: &'a str,
        segment: &'a str,
    ) -> Result<(), Error> {
        if self
            .members
            .get(session)
            .and_then(|m| m.get(series))
            .copied()
            != Some(segment)
        {
            return Err(Invalid(
                "観測または欠測が転記対象のセッション・系列・区間と一致しません",
            ));
        }
        if blank(clock)
            || self
                .clocks
                .insert(session, clock)
                .is_some_and(|old| old != clock)
        {
            return Err(Invalid("固定メンバーの記録中に時計の世代が変わりました"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Scope<'a> {
    Series(&'a str),
    Session(&'a str),
}

type Intervals<'a> = BTreeMap<(Scope<'a>, i64), i64>;

fn gaps<'a>(
    day: &'a Day,
    sessions: &mut Sessions<'a>,
    gap_commits: &mut HashSet<u64>,
) -> Result<Intervals<'a>, Error> {
    let mut intervals = BTreeMap::new();
    let mut receipts = HashMap::new();
    for gap in &day.gaps {
        let id = gap.series_id.as_str();
        sessions.check(&gap.session_id, &gap.clock_epoch, id, &gap.segment_id)?;
        if blank(&gap.gap_id)
            || !(1..=day.commit_limit).contains(&gap.commit_version)
            || blank(&gap.reason)
            || gap.from_ms < day.from_ms
            || gap.to_ms > day.to_ms
            || gap.to_ms > gap.observed_at_ms
            || gap.from_ms >= gap.to_ms
            || intervals
                .insert((Scope::Series(id), gap.from_ms), gap.to_ms)
                .is_some()
        {
            return Err(Invalid("欠測範囲または識別情報が不正です"));
        }
        // 1 回の欠測はセッションの全メンバーに共通。複数系列への展開で
        // 確定位置・時刻・理由が異なる行を同じ欠測として扱わない。
        let facts = (
            gap.commit_version,
            gap.from_ms,
            gap.to_ms,
            gap.observed_at_ms,
            &gap.reason,
        );
        let (previous, count) = receipts
            .entry((gap.session_id.as_str(), &gap.gap_id))
            .or_insert((facts, 0usize));
        if *previous != facts {
            return Err(Invalid("同じ欠測 ID に異なる内容があります"));
        }
        if *count == 0
            && (!gap_commits.insert(gap.commit_version)
                || intervals
                    .insert((Scope::Session(&gap.session_id), gap.from_ms), gap.to_ms)
                    .is_some())
        {
            return Err(Invalid("欠測の確定位置または区間が重複しています"));
        }
        *count += 1;
    }
    // 対象外の系列は check で、同一系列の二重計上は開始時刻の重複で拒否済み。
    for ((session, _), (_, count)) in receipts {
        if sessions.members[session].len() != count {
            return Err(Invalid(
                "セッション共通の欠測が転記対象の全系列に展開されていません",
            ));
        }
    }
    let mut last = None;
    for (&(id, start), &end) in &intervals {
        if last.is_some_and(|(prev, to)| prev == id && to > start) {
            return Err(Invalid(
                "同じ系列またはセッションの欠測範囲が重複しています",
            ));
        }
        last = Some((id, end));
    }
    Ok(intervals)
}

impl Observation {
    fn actual_source(&self) -> bool {
        matches!(
            self.source,
            Some(Source::Real | Source::Computed | Source::Internal | Source::Db)
        )
    }

    fn reason_matches(&self, observed: bool) -> bool {
        match self.reason {
            // 除外する値を理由のない NULL にすると正本の欠測証拠を復元できない。
            None => {
                self.value.is_some() && self.quality == Some(Quality::Good) && self.actual_source()
            }
            Some(Reason::Bad) => self.quality == Some(Quality::Bad),
            Some(Reason::Stale) => self.quality == Some(Quality::Stale),
            Some(Reason::UnknownQuality) => self.quality == Some(Quality::Unknown),
            Some(Reason::SimulationExcluded) => {
                matches!(
                    self.source,
                    Some(Source::Simulation | Source::DerivedSimulation)
                )
            }
            Some(Reason::UnknownSource) => self.source == Some(Source::Unknown),
            Some(Reason::SourceUnavailable | Reason::Unresolved | Reason::IdentityPending) => {
                !observed && self.value.is_none()
            }
            Some(Reason::MissingValue | Reason::NonFinite | Reason::TypeMismatch) => {
                self.value.is_none() && self.quality == Some(Quality::Good) && self.actual_source()
            }
        }
    }

    fn project(&self, mapping: &Mapping) -> Result<Option<f64>, Error> {
        let observed =
            self.quality.is_some() || self.source.is_some() || self.source_time_ms.is_some();
        if (observed && self.source_epoch.is_none())
            || self
                .source_epoch
                .as_ref()
                .is_some_and(|epoch| epoch.hub_instance_id != mapping.hub_instance_id)
            || self.source.is_some_and(|source| source != mapping.source)
        {
            return Err(Invalid("観測の由来または世代が系列と一致しません"));
        }
        if !self.reason_matches(observed) {
            return Err(Invalid("無値の理由が観測内容と一致しません"));
        }
        let value = match (self.value, mapping.value_type) {
            (Some(Value::Number(n)), ValueType::Number) if n.is_finite() => n,
            (Some(Value::Bool(v)), ValueType::Bool) => f64::from(u8::from(v)),
            (None, _) => return Ok(None),
            _ => return Err(Invalid("値の型または有限性が不正です")),
        };
        // 品質不良時の直前値や模擬値を、数値が付いているだけで実績にしない。
        if self.reason.is_some() {
            return Ok(None);
        }
        if self.source_time_ms.is_none() {
            return Err(Invalid("有効な観測には元の時刻が必要です"));
        }
        Ok(Some(value))
    }
}

/// 転記には単一の読み取り断面を渡す。コミット上限だけで締めの可否は判断しない。
/// 構成のタグ型は数値が f64、真偽値が bit。時刻のない欠測は補間しない。
/// 出力先は新規の作業ディレクトリ。中断・失敗した領域への追記は行わない。
pub async fn stage_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    day: &Day,
) -> Result<(), Error> {
    check_period(date, day)?;
    let (rows, evidence) = prepare(day, config)?;
    staged::write_day(dir, date, config, &rows, &evidence).await?;
    Ok(())
}

/// 未公開の転記先の構成・実績行・付随記録を、正本の断面から再生成した期待値と照合する。
///
/// Host は転記時と同じ確定位置・範囲に固定した正本から、転記先の [`read_day`] に
/// 依存せず `expected` を組み立てる。転記入力と期待値の両方から漏れた観測や
/// 共通欠測は検出できないため、正本の対象一覧・件数・欠測証拠を独立に確認する。
///
/// [`stage_day`] と同じく、同一系列・セッション・連番の同内容の観測は初出だけを残す。
/// それ以外は付随記録の各配列の順序も照合するため、読み出し順を固定すること。
/// 部分日の照合もできる。成功は指定範囲での一致のみを示し、日締めの可否判定、
/// 世代の公開・再公開や進捗の更新は行わない。
pub async fn verify_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    expected: &Day,
) -> Result<(), Error> {
    verify_evidence(dir, date, config, expected).await?;
    Ok(())
}

async fn verify_evidence(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    expected: &Day,
) -> Result<Vec<u8>, Error> {
    check_period(date, expected)?;
    let (rows, evidence) = prepare(expected, config)?;
    staged::verify_day(dir, date, config, &rows, &evidence).await?;
    Ok(evidence)
}

/// Host が信頼できる公開ポインタに保存する照合結果。署名や最新性の証明ではない。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaySeal {
    commit_limit: u64,
    evidence_sha256: [u8; 32],
}

impl DaySeal {
    pub fn commit_limit(&self) -> u64 {
        self.commit_limit
    }
}

/// [`verify_day`] と同様、Host が正本から独立に作成した期待値と照合する。
/// 固定 UTC オフセットの現地日全体を対象とし、全対応と全メンバーについて
/// 観測または明示欠測が少なくとも一件あることを要求する。
///
/// 周期ごとの完全性、所有者と世代の最新性の確認、照合から公開までの専有、
/// 進捗と照合結果を含む公開ポインタの原子的な置換は Host が担う。
pub async fn verify_sealed_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    expected: &Day,
) -> Result<DaySeal, Error> {
    verify_seal(dir, date, config, expected, None).await
}

/// [`verify_sealed_day`] と同じ照合に、正本から時系列順に取得した全セッションの
/// 区間を用いる。対象日を隙間・重複なく分割し、その日の区間に採取予定がない
/// メンバーに限り証拠がなくてもよい。全周期の完全性の確認は Host が担う。
/// Host は再検査用に同じ区間列を保持すること。
pub async fn verify_sealed_day_with_windows(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    expected: &Day,
    windows: &[SessionWindow],
) -> Result<DaySeal, Error> {
    verify_seal(dir, date, config, expected, Some(windows)).await
}

async fn verify_seal(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    expected: &Day,
    windows: Option<&[SessionWindow]>,
) -> Result<DaySeal, Error> {
    // verify_evidence で両端が指定日に収まることも確認する。
    if expected.to_ms.checked_sub(expected.from_ms) != Some(86_400_000)
        || !expected.unknown_coverage.is_empty()
    {
        return Err(Invalid("現地日全体の対象範囲を確定する必要があります"));
    }
    check_coverage(expected, windows)?;
    let evidence = verify_evidence(dir, date, config, expected).await?;
    let mut digest = Sha256::digest(&evidence);
    if let Some(windows) = windows {
        digest = Sha256::new()
            .chain_update(b"banto-collect:session-windows:v1\0")
            .chain_update(digest)
            .chain_update(serde_json::to_vec(windows)?)
            .finalize();
    }
    Ok(DaySeal {
        commit_limit: expected.commit_limit,
        evidence_sha256: digest.into(),
    })
}

fn check_windows<'a>(
    day: &Day,
    windows: &'a [SessionWindow],
) -> Result<HashMap<&'a str, &'a SessionWindow>, Error> {
    let mut by_id = HashMap::new();
    let mut next = day.from_ms;
    for w in windows {
        let end = w.end_ms.min(day.to_ms);
        if w.start_ms.max(day.from_ms) != next
            || next >= end
            || by_id.insert(w.session_id.as_str(), w).is_some()
        {
            return Err(Invalid("セッションの順序・区間または識別子が不正です"));
        }
        next = end;
    }
    let ids: HashSet<_> = day
        .session_members
        .iter()
        .map(|m| m.session_id.as_str())
        .collect();
    if next != day.to_ms || ids.len() != by_id.len() || ids.iter().any(|id| !by_id.contains_key(id))
    {
        return Err(Invalid(
            "セッション区間が対象日または固定メンバーと一致しません",
        ));
    }
    if day.observations.iter().any(|o| {
        by_id
            .get(o.session_id.as_str())
            .is_none_or(|w| !(w.start_ms..w.end_ms).contains(&o.sample_time_ms))
    }) || day.gaps.iter().any(|g| {
        by_id
            .get(g.session_id.as_str())
            .is_none_or(|w| g.from_ms < w.start_ms || g.to_ms > w.end_ms)
    }) {
        return Err(Invalid("観測または欠測が所属セッションの区間外です"));
    }
    Ok(by_id)
}

fn check_coverage(day: &Day, windows: Option<&[SessionWindow]>) -> Result<(), Error> {
    // 観測件数によらず、未確認の対象だけを保持する。
    let mut members: HashSet<_> = day
        .session_members
        .iter()
        .map(|m| (&m.series_id, &m.segment_id, &m.session_id))
        .collect();
    let mut mappings: HashSet<_> = day
        .mappings
        .iter()
        .map(|m| (&m.series_id, &m.segment_id))
        .collect();
    if let Some(windows) = windows {
        let by_id = check_windows(day, windows)?;
        let periods: HashMap<_, _> = day
            .mappings
            .iter()
            .map(|m| ((&m.series_id, &m.segment_id), i128::from(m.period_ms)))
            .collect();
        for m in &day.session_members {
            let key = (&m.series_id, &m.segment_id);
            let period = periods
                .get(&key)
                .copied()
                .filter(|p| *p > 0)
                .ok_or(Invalid(
                    "セッションの系列・区間に有効な採取周期がありません",
                ))?;
            let w = by_id[m.session_id.as_str()];
            // 日の開始より前から続く周期の位相を保ち、極端な時刻の差も i128 で扱う。
            let from = i128::from(w.start_ms.max(day.from_ms));
            let first = from + (i128::from(w.start_ms) - from).rem_euclid(period);
            if first >= i128::from(w.end_ms.min(day.to_ms)) {
                members.remove(&(&m.series_id, &m.segment_id, &m.session_id));
                mappings.remove(&key);
            }
        }
    }
    for (series, segment, session) in day
        .observations
        .iter()
        .map(|o| (&o.series_id, &o.segment_id, &o.session_id))
        .chain(
            day.gaps
                .iter()
                .map(|g| (&g.series_id, &g.segment_id, &g.session_id)),
        )
    {
        members.remove(&(series, segment, session));
        mappings.remove(&(series, segment));
        if members.is_empty() && mappings.is_empty() {
            break;
        }
    }
    if !members.is_empty() || !mappings.is_empty() {
        return Err(Invalid(
            "観測も明示欠測もない系列・区間またはセッションのメンバーがあります",
        ));
    }
    Ok(())
}

/// Host が不変に保つ公開済みの日を、公開時の構成とポインタの照合結果で再検査する。
/// 読み戻した付随記録だけで公開の可否を判断しない。
pub async fn reopen_sealed_day(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    seal: &DaySeal,
) -> Result<Day, Error> {
    reopen(dir, date, config, seal, None).await
}

/// [`verify_sealed_day_with_windows`] と同じ正本由来の区間列で公開済みの日を再検査する。
/// 区間列を使わない [`verify_sealed_day`] の照合結果とは交換できない。
pub async fn reopen_sealed_day_with_windows(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    seal: &DaySeal,
    windows: &[SessionWindow],
) -> Result<Day, Error> {
    reopen(dir, date, config, seal, Some(windows)).await
}

async fn reopen(
    dir: &Path,
    date: LocalDate,
    config: &StoreConfig,
    seal: &DaySeal,
    windows: Option<&[SessionWindow]>,
) -> Result<Day, Error> {
    let day = read_day(dir, date).await?;
    if verify_seal(dir, date, config, &day, windows).await? != *seal {
        return Err(Invalid("公開時の照合結果と一致しません"));
    }
    Ok(day)
}

fn prepare(day: &Day, config: &StoreConfig) -> Result<(Vec<StagedRow>, Vec<u8>), Error> {
    let columns = columns(day, config)?;
    let mut sessions = Sessions::new(day, &columns)?;
    let mut gap_commits = HashSet::new();
    let gaps = gaps(day, &mut sessions, &mut gap_commits)?;
    let mut ids = HashMap::new();
    let mut times = HashSet::new();
    let mut ticks = HashMap::new();
    let mut commits = HashMap::new();
    let mut epochs = HashMap::new();
    let mut rows = BTreeMap::new();
    let mut duplicates = HashSet::new();
    for (position, o) in day.observations.iter().enumerate() {
        let series = o.series_id.as_str();
        let column = columns
            .get(&(series, o.segment_id.as_str()))
            .ok_or(Invalid("未登録の系列・区間です"))?;
        let t = o.sample_time_ms;
        sessions.check(&o.session_id, &o.clock_epoch, series, &o.segment_id)?;
        if o.sequence == 0
            || !(1..=day.commit_limit).contains(&o.commit_version)
            || gap_commits.contains(&o.commit_version)
            || !(day.from_ms..day.to_ms).contains(&t)
        {
            return Err(Invalid("観測の識別情報、採取時刻または確定位置が不正です"));
        }
        let tick = (&o.session_id, o.sequence);
        if let Some(previous) = ids.insert((series, tick), o) {
            if previous != o {
                return Err(Invalid("同じ観測 ID に異なる内容があります"));
            }
            duplicates.insert(position);
            continue;
        }
        let context = (o.commit_version, &o.clock_epoch, t, o.ingested_at_ms);
        if ticks
            .insert(tick, context)
            .is_some_and(|old| old != context)
            || commits
                .insert(o.commit_version, tick)
                .is_some_and(|old| old != tick)
            || o.source_epoch.as_ref().is_some_and(|epoch| {
                epochs
                    .insert((tick, &epoch.hub_instance_id), epoch)
                    .is_some_and(|old| old != epoch)
            })
        {
            return Err(Invalid("同じ採取の確定位置・時刻・世代が一致しません"));
        }
        if !times.insert((series, t))
            || [Scope::Series(series), Scope::Session(&o.session_id)]
                .into_iter()
                .any(|scope| {
                    gaps.range((scope, i64::MIN)..=(scope, t))
                        .next_back()
                        .is_some_and(|(_, end)| t < *end)
                })
        {
            return Err(Invalid(
                "同じ系列の採取時刻が他の観測または欠測と重なります",
            ));
        }
        let value = o.project(column.mapping)?;
        let group = column.group;
        let row = rows.entry((group, t)).or_insert_with(|| StagedRow {
            group_index: group,
            ptime: t,
            values: vec![None; config.groups[group].tags.len()],
        });
        row.values[column.index] = value;
    }
    // 確定順を維持し、重複があったときだけ付随記録用に複製する。
    let mut normalized = std::borrow::Cow::Borrowed(day);
    if !duplicates.is_empty() {
        let mut pos = 0;
        normalized.to_mut().observations.retain(|_| {
            let keep = !duplicates.contains(&pos);
            pos += 1;
            keep
        });
    }
    let bytes = serde_json::to_vec(&Evidence {
        version: FORMAT,
        day: normalized.as_ref(),
    })?;
    Ok((rows.into_values().collect(), bytes))
}

/// 未公開の日ファイルから入力断面を読み戻す。同一内容の再送は一度だけ現れる。
pub async fn read_day(dir: &Path, date: LocalDate) -> Result<Day, Error> {
    let bytes = staged::read_evidence(dir, date).await?;
    let Evidence::<Day> { version, day } = serde_json::from_slice(&bytes)?;
    if version != FORMAT {
        return Err(Invalid("付随記録の版に対応していません"));
    }
    check_period(date, &day)?;
    Ok(day)
}
