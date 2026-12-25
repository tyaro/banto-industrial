//! 複数のタグを PLC への 1 回の要求と応答で読む `POST /api/v1/values/read-now` の本体
//! (#1670 の 3、docs/hub/read-now-together-design.md)。
//!
//! 1 件ごとの関門・番地の解決・スケーリングは、単票([`super::execute_read_now`])と同じ関数を
//! 使う。ここが持つのは、全件が同じ 1 つの接続であること、broker へのジョブを 1 つだけ
//! 出すこと、1 件でもだめなら値を返さないこと、読む間に設定か運転が変わったら
//! 返さないことだけ。1 回の要求にまとまるかはドライバの計画が決め、番地からは推測しない。
//!
//! キーの読取りの権限は、単票と同じく口の側([`crate::rest`])が先に確かめる。

use banto_driver_api::{ItemError, TogetherRead};

use super::{
    engineering_value, require_plc_backed, resolve_read_target, ReadNowRejection, ReadNowValue,
};
use crate::controller::{CollectionController, CollectionState, RunId, RunMode};
use crate::hub::{CollectorManager, TagEntry, TagMap};

/// 1 回の要求のタグの上限。
pub const MAX_READ_TOGETHER_TAGS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum TogetherReason {
    /// 要求の形の誤り。
    InvalidTags(String),
    /// 単票と同じ理由。
    Read(ReadNowRejection),
    DifferentConnections,
    NotOneRequest,
    /// ドライバが、1 回の要求で読めるかを答えられない。
    Unsupported,
    /// 読む間に設定か運転が変わった。
    TargetChanged,
}

/// 値を返さない理由。`tag` は原因が 1 件に決まるときだけ。
#[derive(Debug, Clone, PartialEq)]
pub struct TogetherRejection {
    pub tag: Option<String>,
    pub reason: TogetherReason,
}

impl From<TogetherReason> for TogetherRejection {
    fn from(reason: TogetherReason) -> Self {
        Self { tag: None, reason }
    }
}

impl TogetherRejection {
    pub(crate) fn at(tag: &str, reason: ReadNowRejection) -> Self {
        Self {
            tag: Some(tag.to_string()),
            reason: TogetherReason::Read(reason),
        }
    }

    pub fn rest_error_code(&self) -> &'static str {
        match &self.reason {
            TogetherReason::InvalidTags(_) => "invalid_read_tags",
            TogetherReason::Read(rejection) => rejection.rest_error_code(),
            TogetherReason::DifferentConnections => "different_connections",
            TogetherReason::NotOneRequest => "not_one_request",
            TogetherReason::Unsupported => "read_together_unsupported",
            TogetherReason::TargetChanged => "read_target_changed",
        }
    }

    pub fn detail(&self) -> Option<String> {
        let text = match &self.reason {
            TogetherReason::InvalidTags(detail) => detail,
            TogetherReason::Read(rejection) => {
                return rejection.detail().or_else(|| {
                    let text = match rejection {
                        ReadNowRejection::NotPlcBacked => "PLC から読むタグではありません",
                        ReadNowRejection::UnsupportedProtocol => {
                            "この接続のプロトコルはその場読みに対応していません"
                        }
                        ReadNowRejection::NoSession => "収集のセッションがありません",
                        _ => return None,
                    };
                    Some(text.to_string())
                })
            }
            TogetherReason::DifferentConnections => {
                "1 つの PLC 接続のタグだけを指定してください（何も読んでいません）"
            }
            TogetherReason::NotOneRequest => {
                "PLC への 1 回の要求にまとまりません（何も読んでいません）"
            }
            TogetherReason::Unsupported => {
                "この接続のドライバは、1 回の要求でまとめて読むことに対応していません（何も読んでいません）"
            }
            TogetherReason::TargetChanged => {
                "読む間に設定か運転が変わりました。もう一度読んでください"
            }
        };
        Some(text.to_string())
    }
}

/// 要求の形: 1〜[`MAX_READ_TOGETHER_TAGS`] 件で、重複が無いこと。
pub fn check_tags(tags: &[String]) -> Result<(), TogetherReason> {
    if tags.is_empty() || tags.len() > MAX_READ_TOGETHER_TAGS {
        return Err(TogetherReason::InvalidTags(format!(
            "tags は 1〜{MAX_READ_TOGETHER_TAGS} 件にしてください"
        )));
    }
    let mut seen = std::collections::HashSet::new();
    match tags.iter().find(|tag| !seen.insert(tag.as_str())) {
        Some(tag) => Err(TogetherReason::InvalidTags(format!(
            "タグ '{tag}' が重複しています"
        ))),
        None => Ok(()),
    }
}

/// 読む前に控える、設定と運転の世代。catalog を取る前に作る。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReadGeneration {
    epoch: u64,
    run: (CollectionState, RunMode, Option<RunId>),
}

impl ReadGeneration {
    pub(crate) fn capture(manager: &CollectorManager, controller: &CollectionController) -> Self {
        let status = controller.status();
        Self {
            epoch: manager.write_target_epoch(),
            run: (status.state, status.mode, status.run_id),
        }
    }
}

/// 形([`check_tags`])と権限を確かめた `tags` を、1 回の要求で読む。成功は要求の順で全件。
pub(crate) async fn execute_read_together(
    manager: &CollectorManager,
    controller: &CollectionController,
    tags: &[String],
    map: &TagMap,
    generation: ReadGeneration,
) -> Result<Vec<ReadNowValue>, TogetherRejection> {
    let mut entries = Vec::with_capacity(tags.len());
    for tag in tags {
        match map.get(tag) {
            Some(entry) => entries.push((tag.as_str(), entry)),
            None => return Err(TogetherRejection::at(tag, ReadNowRejection::NotFound)),
        }
    }
    let result = read_entries(manager, map, &entries).await;
    // 単票と同じく、読む間に公開が止まったり同名の別タグになったときは値を返さない。
    if let Some(route) = map.publication_route() {
        let published = manager.published(route);
        for (tag, entry) in &entries {
            if published.get(tag).map(|t| t.ids) != Some(entry.ids) {
                return Err(TogetherRejection::at(tag, ReadNowRejection::NotFound));
            }
        }
    }
    if ReadGeneration::capture(manager, controller) != generation {
        return Err(TogetherReason::TargetChanged.into());
    }
    result
}

async fn read_entries(
    manager: &CollectorManager,
    map: &TagMap,
    entries: &[(&str, &TagEntry)],
) -> Result<Vec<ReadNowValue>, TogetherRejection> {
    for (tag, entry) in entries {
        require_plc_backed(entry).map_err(|e| TogetherRejection::at(tag, e))?;
    }
    let connection_id = entries[0].1.ids.0;
    if entries.iter().any(|(_, e)| e.ids.0 != connection_id) {
        return Err(TogetherReason::DifferentConnections.into());
    }
    let mut specs = Vec::with_capacity(entries.len());
    let mut rows = Vec::with_capacity(entries.len());
    for (tag, entry) in entries {
        let (spec, row) = resolve_read_target(manager, map, entry)
            .await
            .map_err(|e| match e {
                // 接続の理由で、このタグだけの原因ではない。
                ReadNowRejection::UnsupportedProtocol => TogetherReason::Read(e).into(),
                e => TogetherRejection::at(tag, e),
            })?;
        specs.push(spec);
        rows.push(row);
    }

    // 単票と同じ non-spawning peek。
    let Some(handle) = manager.sessions().handle_for(connection_id) else {
        return Err(TogetherReason::Read(ReadNowRejection::NoSession).into());
    };
    let results = match handle.read_together(specs).await {
        Ok(Some(TogetherRead::Read(results))) => results,
        Ok(Some(TogetherRead::NotOneRequest)) => return Err(TogetherReason::NotOneRequest.into()),
        Ok(_) => return Err(TogetherReason::Unsupported.into()),
        Err(err) => {
            return Err(TogetherReason::Read(ReadNowRejection::ReadFailed(err.to_string())).into())
        }
    };
    if let Some(failure) = failure(entries, &results) {
        return Err(failure);
    }
    Ok(entries
        .iter()
        .zip(&rows)
        .zip(results.into_iter().flatten())
        .map(|(((tag, _), row), value)| ReadNowValue {
            tag: tag.to_string(),
            value: engineering_value(row, value),
        })
        .collect())
}

/// 1 件でも読めなければ全体の失敗。`Rejected` は「ほかのタグのせいで送っていない」なので、
/// 原因のタグには数えない(`Session::read_batch_together`)。
fn failure(
    entries: &[(&str, &TagEntry)],
    results: &[Result<banto_plc::PlcValue, ItemError>],
) -> Option<TogetherRejection> {
    let failed: Vec<(&str, &ItemError)> = entries
        .iter()
        .zip(results)
        .filter_map(|((tag, _), result)| Some((*tag, result.as_ref().err()?)))
        .collect();
    let mut causes = failed
        .iter()
        .filter(|(_, error)| !matches!(error, ItemError::Rejected(_)));
    let (tag, error) = causes.next().or(failed.first())?;
    let only = causes.next().is_none();
    let reason = TogetherReason::Read(ReadNowRejection::ReadFailed(error.to_string()));
    Some(TogetherRejection {
        tag: only.then(|| tag.to_string()),
        reason,
    })
}
