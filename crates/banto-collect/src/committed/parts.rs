//! 記録計画や構成が日中に変わる場合の、日単位での照合。

use super::{
    check_coverage, verify_evidence, Day, DaySeal, Error, Identities, Invalid, LocalDate,
    SessionWindow, StoreConfig, TstoreError,
};
use banto_tstore::{GroupConfig, TagColumn};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

/// 同じ確定断面の正本から独立に再構成した、現地日の一部分の期待値。
#[derive(Clone, Copy, Debug)]
pub struct DayPart<'a> {
    pub config: &'a StoreConfig,
    pub expected: &'a Day,
    pub windows: &'a [SessionWindow],
}

/// 専用の日別ディレクトリ内の転記先。区間の添字は時系列順で 0 始まり。
pub fn day_part_dir(root: &Path, index: usize) -> PathBuf {
    root.join(format!("part-{index:08}"))
}

fn metadata(path: &Path) -> Result<fs::Metadata, Error> {
    let meta = fs::symlink_metadata(path).map_err(TstoreError::from)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT（ジャンクションを含む）。
        if meta.file_attributes() & 0x400 != 0 {
            return Err(Invalid("転記先に再解析ポイントがあります"));
        }
    }
    if meta.is_symlink() {
        return Err(Invalid("転記先にシンボリックリンクがあります"));
    }
    Ok(meta)
}

fn check_root(root: &Path, count: usize) -> Result<(), Error> {
    if !metadata(root)?.is_dir() {
        return Err(Invalid("日別の転記先がディレクトリではありません"));
    }
    let mut expected: HashSet<_> = (0..count).map(|i| day_part_dir(root, i)).collect();
    for entry in fs::read_dir(root).map_err(TstoreError::from)? {
        let dir = entry.map_err(TstoreError::from)?.path();
        if !expected.remove(&dir) || !metadata(&dir)?.is_dir() {
            return Err(Invalid("日別の転記先に予定外の項目があります"));
        }
        let mut files = fs::read_dir(dir).map_err(TstoreError::from)?;
        let file = files
            .next()
            .transpose()
            .map_err(TstoreError::from)?
            .ok_or(Invalid("区間の転記ファイルがありません"))?;
        if !metadata(&file.path())?.is_file() || files.next().is_some() {
            return Err(Invalid("区間の転記先には通常ファイルが一つだけ必要です"));
        }
    }
    if !expected.is_empty() {
        return Err(Invalid("区間の転記先が不足しています"));
    }
    Ok(())
}

// StoreConfig は Serialize を持たない。列とグループの順を保持し、フィールド追加時に
// ここでも扱いを決めるよう、すべての項目を明示的に取り出す。
fn layout(part: &DayPart<'_>) -> Result<Vec<u8>, Error> {
    let StoreConfig { groups } = part.config;
    let mut ordered = Vec::with_capacity(groups.len());
    for GroupConfig {
        key,
        name,
        period_ms,
        tags,
    } in groups
    {
        let mut columns = Vec::with_capacity(tags.len());
        for TagColumn {
            key,
            name,
            data_type,
            unit,
            decimals,
        } in tags
        {
            columns.push((key, name, data_type, unit, decimals));
        }
        ordered.push((key, name, period_ms, columns));
    }
    Ok(serde_json::to_vec(&(part.windows, ordered))?)
}

/// 現地日全体を覆う転記結果を正本と照合し、全区間に対して一つの照合結果を返す。
///
/// Host が専用の `root` を作り、各 [`day_part_dir`] に [`super::stage_day`] で転記する。
/// 期待値は転記先から作らず、正本の同じ断面から時系列順に組み立てる。
/// 区切りはセッションの境界に限る。全周期の完全性・所有者・最新性の確認、
/// 照合から公開までの専有と公開ポインタの原子的な置換は Host が担う。
pub async fn verify_sealed_parts(
    root: &Path,
    date: LocalDate,
    parts: &[DayPart<'_>],
) -> Result<DaySeal, Error> {
    let first = parts
        .first()
        .ok_or(Invalid("転記する区間がありません"))?
        .expected;
    check_root(root, parts.len())?;
    let mut next = first.from_ms;
    let mut sessions = HashSet::new();
    let mut identities = Identities::default();
    let mut commits = HashMap::new();
    let mut digest = Sha256::new().chain_update(b"banto-collect:day-parts:v1\0");
    for (index, part) in parts.iter().enumerate() {
        let day = part.expected;
        if day.deployment_id != first.deployment_id
            || day.store_id != first.store_id
            || day.owner_generation != first.owner_generation
            || day.commit_limit != first.commit_limit
            || day.utc_offset_ms != first.utc_offset_ms
        {
            return Err(Invalid(
                "区間の配置・記録元・所有世代・確定位置・時差が一致しません",
            ));
        }
        if day.from_ms != next || !day.unknown_coverage.is_empty() {
            return Err(Invalid("転記範囲が連続していないか未確定です"));
        }
        for mapping in &day.mappings {
            identities.check(mapping)?;
        }
        // 同一採取の複数系列や共通欠測の展開は、同じ区間の中でのみ許す。
        // 区間内の衝突は verify_evidence が従来どおり検査する。
        for position in day
            .observations
            .iter()
            .map(|o| o.commit_version)
            .chain(day.gaps.iter().map(|g| g.commit_version))
        {
            if commits
                .insert(position, index)
                .is_some_and(|other| other != index)
            {
                return Err(Invalid("確定位置が複数の区間にまたがっています"));
            }
        }
        for window in part.windows {
            // check_coverage は区間外を切り落とす。日中の境界では切り落としを許さない。
            if !sessions.insert(window.session_id.as_str())
                || (index > 0 && window.start_ms < day.from_ms)
                || (index + 1 < parts.len() && window.end_ms > day.to_ms)
            {
                return Err(Invalid("セッションが複数の区間にまたがっています"));
            }
        }
        check_coverage(day, Some(part.windows))?;
        let dir = day_part_dir(root, index);
        let evidence = verify_evidence(&dir, date, part.config, day).await?;
        // 区間ごとに固定長 2 個のダイジェストを順に連結する。
        digest.update(Sha256::digest(evidence));
        digest.update(Sha256::digest(layout(part)?));
        next = day.to_ms;
    }
    // 各区間は verify_evidence が同じ指定日内に収まることを確認済み。
    if next.checked_sub(first.from_ms) != Some(86_400_000) {
        return Err(Invalid("区間が現地日全体を覆っていません"));
    }
    Ok(DaySeal {
        commit_limit: first.commit_limit,
        evidence_sha256: digest.finalize().into(),
    })
}

/// Host が不変に保つ公開済みの全区間を、正本由来の期待値と公開時の照合結果で再検査する。
pub async fn reopen_sealed_parts(
    root: &Path,
    date: LocalDate,
    parts: &[DayPart<'_>],
    seal: &DaySeal,
) -> Result<(), Error> {
    if verify_sealed_parts(root, date, parts).await? != *seal {
        return Err(Invalid("区間の照合結果が公開時と一致しません"));
    }
    Ok(())
}
