//! 構成パッケージの書き出しが読む口（docs/simple-tag-setup-design.md §4.4）。
//!
//! パッケージはタグの「以前の設定で読み取り専用」の印を運べない。設定と印の確認が別の時点だと、
//! 間に削除・移動されたタグが印なしで書き出されるので、1 つの読取り transaction で読む。
use super::plc_connections::responses_from_rows;
use super::{ApiError, Json, PlcConnectionResponse, State, TagRegistryState};
use crate::write_permission::{
    blocked_read_only_tags, tag_responses, BlockedReadOnlyTag, TagResponse,
};
use banto_collect::RegistrySnapshot;
use banto_core::BantoError;
use banto_tags::CollectionGroup;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfigPackageRegistry {
    /// 3 つとも、一覧の口（`GET /api/plc-connections` など）と同じ形・同じ順。
    plc_connections: Vec<PlcConnectionResponse>,
    collection_groups: Vec<CollectionGroup>,
    tags: Vec<TagResponse>,
    /// 1 件でもあれば、画面は書き出さない。
    blocked_read_only_tags: Vec<BlockedReadOnlyTag>,
}

/// `GET /api/config-package/registry`。権限は一覧の口と同じ（ログイン中なら読める）。
pub(super) async fn config_package_registry(
    State(state): State<TagRegistryState>,
) -> Result<Json<ConfigPackageRegistry>, ApiError> {
    let snapshot = RegistrySnapshot::load(&state.manager.pool())
        .await
        .map_err(|err| BantoError::Storage(err.to_string()))?;
    // 印の判断は保存値。応答のタグを実効値にする前に求める。
    let blocked_read_only_tags = blocked_read_only_tags(state.manager.registry(), &snapshot);
    let tags = tag_responses(
        state.manager.registry(),
        &snapshot.connections,
        &snapshot.groups,
        snapshot.tags,
    );
    Ok(Json(ConfigPackageRegistry {
        plc_connections: responses_from_rows(
            &state.plc_connections,
            snapshot.connections,
            &snapshot.secrets,
        ),
        collection_groups: snapshot.groups,
        tags,
        blocked_read_only_tags,
    }))
}
