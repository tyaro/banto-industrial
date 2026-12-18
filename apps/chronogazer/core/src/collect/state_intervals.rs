//! 現在の所属グループで1タグの状態区間を読む。移動前のグループは参照しない。

use banto_core::BantoError;
use banto_historian::archive::archive_root;
use banto_tsquery::{TsQuery, TsQueryError};
use serde::Serialize;

use super::history::{
    field_error, run_long_read, HISTORY_LONG_READ_THRESHOLD_MS, HISTORY_LONG_READ_TIMEOUT,
    HISTORY_MAX_WINDOW_MS, HISTORY_READ_TIMEOUT,
};
use super::{CollectorService, Readout};

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StateInterval {
    pub from_ms: i64,
    pub to_ms: i64,
    /// 欠測・状態不明は null。
    pub value: Option<i64>,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StateTotal {
    pub value: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StateIntervals {
    /// 現在の所属先の設定。過去の記録を生成したときの状態ではない。
    pub simulation: bool,
    pub from_ms: i64,
    pub to_ms: i64,
    pub intervals: Vec<StateInterval>,
    pub totals: Vec<StateTotal>,
    pub running_ms: i64,
    pub stopped_ms: i64,
    pub unknown_ms: i64,
}

impl StateIntervals {
    fn from_query(result: banto_tsquery::StateIntervals, simulation: bool) -> Self {
        let intervals = result
            .intervals
            .into_iter()
            .map(|row| StateInterval {
                from_ms: row.from_ms,
                to_ms: row.to_ms,
                value: row.value,
                duration_ms: row.duration_ms,
            })
            .collect();
        let totals = result
            .totals
            .into_iter()
            .map(|row| StateTotal {
                value: row.value,
                duration_ms: row.duration_ms,
            })
            .collect();
        Self {
            simulation,
            from_ms: result.from_ms,
            to_ms: result.to_ms,
            intervals,
            totals,
            running_ms: result.running_ms,
            stopped_ms: result.stopped_ms,
            unknown_ms: result.unknown_ms,
        }
    }
}

fn invalid(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![field_error(field, message)],
    }
}

const MAX_SAFE_INTEGER: i64 = (1_i64 << 53) - 1;
const INVALID_VALUES: &str =
    "稼働値は -9007199254740991〜9007199254740991 の整数を1〜256個指定してください";
const INVALID_TAG: &str = "現在登録されているビットまたは整数のタグを指定してください";
const INVALID_INTERVALS: &str = concat!(
    "期間を短くするか、記録値を確認してください。",
    "10万区間を超える場合や、整数でない値・扱える範囲を超えた値を含む場合は集計できません"
);

fn validate(
    tag_id: i64,
    from_ms: i64,
    to_ms: i64,
    running_values: &[i64],
) -> Result<(), BantoError> {
    if !(1..=MAX_SAFE_INTEGER).contains(&tag_id) {
        return Err(invalid("tagId", "対象のタグを1つ指定してください"));
    }
    if !(1..=256).contains(&running_values.len())
        || running_values
            .iter()
            .any(|v| !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(v))
    {
        return Err(invalid("runningValues", INVALID_VALUES));
    }
    for (field, value) in [("fromMs", from_ms), ("toMs", to_ms)] {
        if !(-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
            return Err(invalid(field, "時刻が指定できる範囲を超えています"));
        }
    }
    if !(1..=HISTORY_MAX_WINDOW_MS).contains(&(to_ms - from_ms)) {
        return Err(invalid("toMs", "終了は開始より後、31日以内にしてください"));
    }
    Ok(())
}

impl CollectorService {
    /// 開始を含み終了を含まない状態区間。停止中も読める。短期間も履歴の長い読み出しと同じ同時実行枠を使う。
    pub async fn state_intervals(
        &self,
        tag_id: i64,
        from_ms: i64,
        to_ms: i64,
        running_values: Vec<i64>,
    ) -> Result<Readout<StateIntervals>, BantoError> {
        validate(tag_id, from_ms, to_ms, &running_values)?;
        let pool = self.inner.ctx.pool.clone();
        let place = self.inner.ctx.data_place();
        let query = TsQuery::with_place(place.clone()).with_archive(archive_root(&place));
        let read = async move {
            let tag = sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT t.collection_group_id, t.data_type, c.simulation FROM tags t
                 JOIN collection_groups g ON g.id=t.collection_group_id
                 JOIN plc_connections c ON c.id=g.plc_connection_id WHERE t.id=?",
            )
            .bind(tag_id)
            .fetch_optional(&pool)
            .await;
            let (group, simulation) = match tag {
                Ok(Some((group, ty, simulation)))
                    if matches!(
                        ty.as_str(),
                        "bit" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64"
                    ) =>
                {
                    (group, simulation)
                }
                Ok(_) => return Err(invalid("tagId", INVALID_TAG)),
                Err(err) => {
                    eprintln!("banto: 状態区間のタグを読めません: {err}");
                    return Ok(Readout::Unavailable);
                }
            };
            // 設定変更前の記録も読むので、現在の周期ではなく許容周期の最大を使う。
            let max_period_ms = banto_tags::ALLOWED_PERIOD_MS
                .iter()
                .copied()
                .max()
                .and_then(|period| u32::try_from(period).ok())
                .expect("許容する記録周期は 1 つ以上あり、u32 に収まる");
            let result = query
                .read_state_intervals(
                    &format!("grp:{group}"),
                    &format!("tag:{tag_id}"),
                    from_ms,
                    to_ms,
                    &running_values,
                    max_period_ms,
                )
                .await;
            match result {
                Ok(data) => Ok(Readout::Ready {
                    data: StateIntervals::from_query(data, simulation),
                }),
                Err(TsQueryError::InvalidInput(_)) => Err(invalid("toMs", INVALID_INTERVALS)),
                Err(err) => {
                    eprintln!("banto: 状態区間の読み出しに失敗しました: {err}");
                    Ok(Readout::Unavailable)
                }
            }
        };
        let timeout = if to_ms - from_ms > HISTORY_LONG_READ_THRESHOLD_MS {
            HISTORY_LONG_READ_TIMEOUT
        } else {
            HISTORY_READ_TIMEOUT
        };
        run_long_read(&self.inner.history_long_reads, timeout, read)
            .await
            .unwrap_or(Ok(Readout::Unavailable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::history::tests::{
        connection, group, group_config, tag, BASE_MS, OFFSET_MS,
    };
    use crate::test_support::{drivers, TempDir};
    use banto_tstore::{ManualClock, StoreConfig, TsWriter};
    use std::sync::Arc;

    #[test]
    fn accepts_only_safe_integers_and_bounded_windows() {
        assert!(validate(1, 0, HISTORY_MAX_WINDOW_MS, &[MAX_SAFE_INTEGER; 256]).is_ok());
        for values in [
            vec![],
            vec![1; 257],
            vec![MAX_SAFE_INTEGER + 1],
            vec![i64::MIN],
        ] {
            assert!(validate(1, 0, 1, &values).is_err());
        }
        for (from, to) in [
            (0, 0),
            (1, 0),
            (0, HISTORY_MAX_WINDOW_MS + 1),
            (i64::MIN, i64::MAX),
            (MAX_SAFE_INTEGER, MAX_SAFE_INTEGER + 1),
        ] {
            assert!(validate(1, from, to, &[1]).is_err());
        }
        assert!(validate(0, 0, 1, &[1]).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn short_state_query_waits_for_history_permit() {
        let dir = TempDir::new();
        let pool = crate::db::init_db_memory().await.unwrap();
        let conn = connection(&pool, "plc", false).await;
        let group = group(&pool, "line", conn, 1000).await;
        let tag = tag(&pool, "mode", group).await;
        let svc = CollectorService::new(pool, dir.path().to_path_buf(), drivers());
        let gate = &svc.inner.history_long_reads;
        let count = gate.available_permits();
        let held = gate.acquire_many(count as u32).await.unwrap();
        let read = svc.state_intervals(tag, BASE_MS, BASE_MS + 1000, vec![1]);
        tokio::pin!(read);
        assert!(futures_util::poll!(&mut read).is_pending());
        // 処理時間ではなく、解放した札が待機中の読み出しに 1 枚渡ることで確かめる。
        drop(held);
        assert_eq!(gate.available_permits(), count - 1);
        assert_eq!(read.await.unwrap().data().unwrap().unknown_ms, 1000);
        assert_eq!(gate.available_permits(), count);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reads_recorded_states_after_collection_stops_and_validates_current_type() {
        let dir = TempDir::new();
        let pool = crate::db::init_db_memory().await.unwrap();
        let conn = connection(&pool, "plc", false).await;
        let group = group(&pool, "line", conn, 1000).await;
        let tag = tag(&pool, "mode", group).await;
        let mut config = group_config(group, 1000, &[tag]);
        config.tags[0].data_type = "u16".into();
        let writer = TsWriter::open(
            dir.path(),
            StoreConfig {
                groups: vec![config],
            },
            Arc::new(ManualClock::new(BASE_MS, OFFSET_MS)),
        )
        .await
        .unwrap();
        for (i, value) in [Some(1.), Some(1.), Some(0.), Some(0.)]
            .into_iter()
            .enumerate()
        {
            writer
                .append(&format!("grp:{group}"), BASE_MS + i as i64 * 1000, &[value])
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
        let svc = CollectorService::new(pool.clone(), dir.path().to_path_buf(), drivers());
        let read = || svc.state_intervals(tag, BASE_MS, BASE_MS + 3000, vec![1]);
        let result = read().await.unwrap();
        let data = result.data().unwrap();
        assert!(!data.simulation);
        assert_eq!(
            (data.running_ms, data.stopped_ms, data.unknown_ms),
            (2000, 1000, 0)
        );
        assert_eq!(data.intervals.len(), 2);
        assert_eq!(data.intervals[0].value, Some(1));
        assert_eq!(data.intervals[1].to_ms, BASE_MS + 3000);
        sqlx::query("UPDATE plc_connections SET simulation=1 WHERE id=?")
            .bind(conn)
            .execute(&pool)
            .await
            .unwrap();
        assert!(read().await.unwrap().data().unwrap().simulation);
        sqlx::query("UPDATE tags SET data_type='f32' WHERE id=?")
            .bind(tag)
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(read().await, Err(BantoError::Validation { .. })));
    }
}
