//! 前の版の DB のグループの書込みの許可を、起動時に 1 回だけ決める
//! （docs/simple-tag-setup-design.md §4.4）。原則: **更新の前後で、どのタグの可否も変えない**。
//!
//! 前の版の `collection_groups.writable`（旧名 `default_writable`）は新しいタグの初期値に
//! すぎず、タグの可否は `tags.writable` だけで決まっていた。そこで:
//!
//! | グループの中の書ける種類のタグ | グループの許可 |
//! | --- | --- |
//! | 1 つでも `tags.writable` が 1 | 許可する |
//! | 全部 0 | 許可しない |
//! | 書ける種類のタグが無い | 今の値のまま |
//!
//! `tags.writable` は書き換えない（0 は「以前の設定で読み取り専用」の印として残る）。
//!
//! **ドライバが無い・番地を解釈できないタグ（[`WriteCapability::Unknown`]）も数える**。
//! 印が 0 なら「不可」。印が 1 なら、今は書けなくても「可」と数える。許可したグループの
//! 可否は「印が 1 で、書ける種類」になり、前の版の式とちょうど同じなので、今の可否も、
//! 後からドライバを入れたときの可否も前の版と変わらず、書けるタグは増えない（同じグループの
//! 書けなかったタグは印の 0 で止まったまま）。逆に「不可」と数えると、書けるようにしてあった
//! 接続のドライバを後から入れたときに、前の版では書けたタグが黙って書けなくなる。
//!
//! 値の決定・完了の印・古い形の反映待ちの扱いは 1 つの取引で確定する。失敗したら全部戻り、
//! DB を開く処理（`crate::db`）が失敗して Hub は起動しない。書込みの受付も始まらない。

use super::{write_capability, WriteCapability};
use crate::config_bundle::{ownership::Carry, snapshot::Target};
use banto_driver_api::DriverRegistry;
use banto_tags::{CollectionGroup, PlcConnection, Tag};
use sqlx::SqlitePool;
use std::collections::HashMap;

/// グループの中のタグの（書ける種類か、`tags.writable`）から許可を決める。`None` は今の値のまま。
fn decide(tags: impl IntoIterator<Item = (WriteCapability, bool)>) -> Option<bool> {
    tags.into_iter()
        .filter(|(capability, _)| {
            !matches!(
                capability,
                WriteCapability::ReadOnly | WriteCapability::DriverReadOnly
            )
        })
        .map(|(_, stored)| stored)
        .reduce(|a, b| a || b)
}

/// 済んでいなければ移行する。`registry` を持たない入口（昇格ヘルパーなど）では番地の種類が
/// 分からないので、グループのある DB には触らず、次の Hub の起動に任せる（印も付けない）。
pub(crate) async fn run(
    pool: &SqlitePool,
    registry: Option<&DriverRegistry>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let done: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM hub_group_write_permission_migration WHERE id = 1)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if done {
        return tx.rollback().await;
    }
    let groups: Vec<CollectionGroup> = sqlx::query_as("SELECT * FROM collection_groups")
        .fetch_all(&mut *tx)
        .await?;
    let mut changed = Vec::new();
    if !groups.is_empty() {
        let Some(registry) = registry else {
            return tx.rollback().await;
        };
        let connections: HashMap<i64, PlcConnection> =
            sqlx::query_as::<_, PlcConnection>("SELECT * FROM plc_connections")
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .map(|c| (c.id, c))
                .collect();
        let mut tags: HashMap<i64, Vec<Tag>> = HashMap::new();
        for tag in sqlx::query_as::<_, Tag>("SELECT * FROM tags")
            .fetch_all(&mut *tx)
            .await?
        {
            tags.entry(tag.collection_group_id).or_default().push(tag);
        }
        // 値を決めるのは移行で、束の設定の手動の変更ではない。
        let carry = Carry::before(&mut tx, Target::AllGroups).await?;
        for group in groups {
            let Some(conn) = connections.get(&group.plc_connection_id) else {
                continue;
            };
            let writable = decide(
                tags.remove(&group.id)
                    .unwrap_or_default()
                    .iter()
                    .map(|tag| {
                        (
                            write_capability(registry, &conn.protocol, tag),
                            tag.stored_writable,
                        )
                    }),
            );
            if let Some(writable) = writable.filter(|w| *w != group.writable) {
                sqlx::query("UPDATE collection_groups SET writable = ? WHERE id = ?")
                    .bind(writable)
                    .bind(group.id)
                    .execute(&mut *tx)
                    .await?;
                changed.push((group.name, writable));
            }
        }
        carry.after(&mut tx).await?;
    }
    // 古い形の反映待ちは適用しない（`crate::rest` の適用も断る）。一覧で気づけるよう、理由を
    // 付けて「失敗」にしておく。取り消しは今までどおりできる。起動の前なので、`applying` は
    // 適用の途中で終わった行で、進んでいるものは無い。
    let refused = sqlx::query(
        "UPDATE pending_changes SET state = 'failed', failure_reason = ?1,
           updated_at = datetime('now')
         WHERE state IN ('pending', 'applying', 'failed')
           AND ((source IN ('collection_groups.create', 'collection_groups.update')
                 AND CASE WHEN json_valid(payload)
                     THEN json_extract(payload, '$.groupForm') END IS NOT ?2)
             OR (source IN ('tags.create', 'tags.update',
                            'tags.batch_create', 'tags.batch_update')
                 AND CASE WHEN json_valid(payload)
                     THEN json_extract(payload, '$.tagForm') END IS NOT ?3))",
    )
    .bind(crate::rest::OLD_QUEUED_CHANGE_MESSAGE)
    .bind(crate::rest::QUEUED_GROUP_FORM)
    .bind(crate::rest::QUEUED_TAG_FORM)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    sqlx::query("INSERT INTO hub_group_write_permission_migration (id) VALUES (1)")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (name, writable) in &changed {
        crate::hub_log::log_line(&format!(
            "banto-hub: 今のタグの設定に合わせて、グループ「{name}」の書込みを{}にしました",
            if *writable {
                "許可"
            } else {
                "許可しない設定"
            }
        ));
    }
    if refused > 0 {
        crate::hub_log::log_line(&format!(
            "banto-hub: 前の版で反映待ちにしたグループ・タグの変更 {refused} 件は適用できません。\
             取り消して、もう一度変更してください"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
