//! 複数のタグを PLC への 1 回の要求と応答で読む `POST /api/v1/values/read-now` の本体
//! (#1670 の 3、docs/hub/read-now-together-design.md)。
//!
//! 番地の解決・スケーリングは、単票([`super::execute_read_now`])と同じ関数を使う。ここが
//! 持つのは、全件が同じ 1 つの接続であること、broker へのジョブを 1 つだけ出すこと、
//! 1 件でもだめなら値を返さないこと、読む間に設定か運転が変わったら返さないことだけ。
//! 1 回の要求にまとまるかはドライバの計画が決め、番地からは推測しない。
//!
//! 適用済みの定義(catalog)・DB の行・生きたセッションの接続の設定が揃っていなければ、
//! 何も送らない。書込みと同じ一組([`WriteSet`])を 1 度だけ読んで照合し、番地の解決と
//! スケーリングにもその行を使う(読み直さない)。セッションとの照合は broker のタスクの中。
//!
//! キーの読取りの権限は、単票と同じく口の側([`crate::rest`])が先に確かめる。

use banto_broker::{WriteExpectation, WriteGeneration};
use banto_driver_api::{ItemError, TogetherRead};

use super::{
    build_plc_read_spec, engineering_value, require_plc_backed, ReadNowRejection, ReadNowValue,
};
use crate::controller::{CollectionController, CollectionState, RunId, RunMode};
use crate::hub::{CollectorManager, TagEntry, TagMap};
use crate::write_path::{read_write_set, WriteRejection, WriteSet};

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
    /// 適用していない設定の変更があるか、読む間に設定か運転が変わった。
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
                "設定の変更がまだ適用されていないか、読む間に設定か運転が変わりました。適用を確かめてから、もう一度読んでください"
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
pub(crate) struct ReadGeneration {
    catalog: WriteGeneration,
    run: (CollectionState, RunMode, Option<RunId>),
}

impl ReadGeneration {
    pub(crate) fn capture(manager: &CollectorManager, controller: &CollectionController) -> Self {
        Self {
            catalog: manager.word_block_generation(),
            run: Self::run(controller),
        }
    }

    fn run(controller: &CollectionController) -> (CollectionState, RunMode, Option<RunId>) {
        let status = controller.status();
        (status.state, status.mode, status.run_id)
    }

    fn is_current(&self, controller: &CollectionController) -> bool {
        self.catalog.is_current() && self.run == Self::run(controller)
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
    let result = read_entries(manager, map, &entries, &generation).await;
    // 単票と同じく、読む間に公開が止まったり同名の別タグになったときは値を返さない。
    if let Some(route) = map.publication_route() {
        let published = manager.published(route);
        for (tag, entry) in &entries {
            if published.get(tag).map(|t| t.ids) != Some(entry.ids) {
                return Err(TogetherRejection::at(tag, ReadNowRejection::NotFound));
            }
        }
    }
    if !generation.is_current(controller) {
        return Err(TogetherReason::TargetChanged.into());
    }
    result
}

async fn read_entries(
    manager: &CollectorManager,
    map: &TagMap,
    entries: &[(&str, &TagEntry)],
    generation: &ReadGeneration,
) -> Result<Vec<ReadNowValue>, TogetherRejection> {
    for (tag, entry) in entries {
        require_plc_backed(entry).map_err(|e| TogetherRejection::at(tag, e))?;
    }
    let connection_id = entries[0].1.ids.0;
    if entries.iter().any(|(_, e)| e.ids.0 != connection_id) {
        return Err(TogetherReason::DifferentConnections.into());
    }
    let mut sets = Vec::with_capacity(entries.len());
    for (tag, entry) in entries {
        match read_write_set(manager, entry.ids.2, Some(generation.run.1)).await {
            // catalog の適用待ちで DB 側だけ非公開グループへ移った場合も値を読まない。
            Ok(set) if !map.group_visible(set.group.id) => {
                return Err(TogetherRejection::at(tag, ReadNowRejection::NotFound))
            }
            Ok(set) => sets.push(set),
            // 行が消えている。残りのタグの公開を見てから、下の件数の違いで断る。
            Err(WriteRejection::WriteTargetChanged(_)) => {}
            Err(err) => {
                let detail = err.detail().unwrap_or_default();
                return Err(TogetherRejection::at(
                    tag,
                    ReadNowRejection::Internal(detail),
                ));
            }
        }
    }
    let target = sets.first().and_then(WriteSet::connection_fingerprint);
    let applied = sets.len() == entries.len()
        && entries.iter().zip(&sets).all(|((_, entry), set)| {
            set.matches_applied(entry, map) && set.connection_fingerprint() == target
        });
    let (true, Some(target), Some(conn)) =
        (applied, target, sets.first().and_then(|s| s.conn.as_ref()))
    else {
        return Err(TogetherReason::TargetChanged.into());
    };

    if !manager.sessions().is_broker_managed(&conn.protocol) {
        return Err(TogetherReason::Read(ReadNowRejection::UnsupportedProtocol).into());
    }
    let mut specs = Vec::with_capacity(entries.len());
    for ((tag, entry), set) in entries.iter().zip(&sets) {
        specs.push(
            build_plc_read_spec(manager.registry(), conn, entry, &set.tag_row)
                .map_err(|e| TogetherRejection::at(tag, e))?,
        );
    }

    // 単票と同じ non-spawning peek。
    let Some(handle) = manager.sessions().handle_for(connection_id) else {
        return Err(TogetherReason::Read(ReadNowRejection::NoSession).into());
    };
    let expected = WriteExpectation {
        target,
        generation: Some(generation.catalog.clone()),
    };
    let results = match handle.read_together(specs, expected).await {
        // broker がセッションを呼ぶ前に断った(全件が同じ答え)。
        Ok(Some(TogetherRead::Read(results)))
            if matches!(results.first(), Some(Err(ItemError::TargetChanged(_)))) =>
        {
            return Err(TogetherReason::TargetChanged.into())
        }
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
        .zip(&sets)
        .zip(results.into_iter().flatten())
        .map(|(((tag, _), set), value)| ReadNowValue {
            tag: tag.to_string(),
            value: engineering_value(&set.tag_row, value),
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
