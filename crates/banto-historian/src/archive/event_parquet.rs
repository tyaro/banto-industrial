//! 出来事の全版を、正本から受け取った順で一時ファイルに書く。公開と失敗時の掃除は呼び手が行う。

use std::fs::File;
use std::sync::Arc;

use arrow_array::{ArrayRef, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use banto_tarchive::raw_parquet::{HashingFile, ROW_GROUP_ROWS, ZSTD_LEVEL};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;

use crate::events::{EventRecord, SnapshotRow};

pub(super) struct EventParquet {
    writer: ArrowWriter<HashingFile>,
    rows: u64,
}

pub(super) struct WrittenEvents {
    pub rows: u64,
    pub size: u64,
    pub hash: String,
}

impl EventParquet {
    pub(super) fn new(file: File) -> Result<Self, String> {
        let level = ZstdLevel::try_new(ZSTD_LEVEL).map_err(|e| e.to_string())?;
        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(level))
            .set_max_row_group_row_count(Some(ROW_GROUP_ROWS))
            .build();
        let schema = batch(&[])?.schema();
        let writer = ArrowWriter::try_new(HashingFile::new(file), schema, Some(props))
            .map_err(|e| e.to_string())?;
        Ok(Self { writer, rows: 0 })
    }

    pub(super) fn write_rows(&mut self, rows: &[SnapshotRow]) -> Result<(), String> {
        self.writer
            .write(&batch(rows)?)
            .map_err(|e| e.to_string())?;
        self.rows += rows.len() as u64;
        Ok(())
    }

    pub(super) fn finish(self) -> Result<WrittenEvents, String> {
        let sink = self.writer.into_inner().map_err(|e| e.to_string())?;
        let (size, hash) = sink.finish().map_err(|e| e.to_string())?;
        Ok(WrittenEvents {
            rows: self.rows,
            size,
            hash,
        })
    }
}

// 列名・型・NULL の可否をここだけで決める。全行に値がある塊でも、任意の列は NULL を許す。
fn batch(rows: &[SnapshotRow]) -> Result<RecordBatch, String> {
    let records = || rows.iter().map(|r| &r.record);
    let number = |f: fn(&EventRecord) -> i64| -> ArrayRef {
        Arc::new(Int64Array::from_iter_values(records().map(f)))
    };
    let text = |f: fn(&EventRecord) -> &str| -> ArrayRef {
        Arc::new(StringArray::from_iter_values(records().map(f)))
    };
    let optional = |f: fn(&EventRecord) -> Option<&str>| -> ArrayRef {
        Arc::new(StringArray::from_iter(records().map(f)))
    };
    let day = StringArray::from_iter_values(records().map(|e| e.day.to_yyyymmdd()));
    let end = Int64Array::from_iter(records().map(|e| e.end_ms));
    let value = Float64Array::from_iter(records().map(|e| e.value));
    let limit = Float64Array::from_iter(records().map(|e| e.limit_value));
    let voided = BooleanArray::from_iter(records().map(|e| Some(e.voided)));
    let latest = BooleanArray::from_iter(rows.iter().map(|r| Some(r.is_latest)));
    let payload =
        StringArray::from_iter(records().map(|e| e.payload.as_ref().map(ToString::to_string)));
    RecordBatch::try_from_iter_with_nullable([
        ("seq", number(|e| e.seq), false),
        ("event_id", text(|e| &e.event_id), false),
        ("revision", number(|e| e.revision), false),
        ("producer", text(|e| &e.producer), false),
        ("producer_event_id", text(|e| &e.producer_event_id), false),
        ("category", text(|e| e.category.as_str()), false),
        ("kind", text(|e| &e.kind), false),
        ("time_ms", number(|e| e.time_ms), false),
        ("end_ms", Arc::new(end), true),
        ("day", Arc::new(day), false),
        ("recorded_at_ms", number(|e| e.recorded_at_ms), false),
        ("tag_key", optional(|e| e.tag_key.as_deref()), true),
        ("tag_name", optional(|e| e.tag_name.as_deref()), true),
        (
            "connection_key",
            optional(|e| e.connection_key.as_deref()),
            true,
        ),
        (
            "connection_name",
            optional(|e| e.connection_name.as_deref()),
            true,
        ),
        ("level", optional(|e| e.level.as_deref()), true),
        ("value", Arc::new(value), true),
        ("limit_value", Arc::new(limit), true),
        ("unit", optional(|e| e.unit.as_deref()), true),
        ("text", optional(|e| e.text.as_deref()), true),
        ("actor_uid", optional(|e| e.actor_uid.as_deref()), true),
        ("actor_name", optional(|e| e.actor_name.as_deref()), true),
        ("voided", Arc::new(voided), false),
        ("payload", Arc::new(payload), true),
        ("is_latest", Arc::new(latest), false),
    ])
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventCategory;
    use arrow_array::Array;
    use banto_tarchive::raw_parquet::sha256_hex_of;
    use banto_tstore::LocalDate;
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

    #[test]
    fn writes_all_revisions_in_order_with_nulls_and_latest_flag() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut writer = EventParquet::new(file.reopen().unwrap()).unwrap();
        let mut row = SnapshotRow {
            record: EventRecord {
                seq: 4,
                event_id: "id".into(),
                revision: 1,
                producer: "p".into(),
                producer_event_id: "source".into(),
                category: EventCategory::Alarm,
                kind: "on".into(),
                time_ms: 100,
                end_ms: Some(200),
                day: LocalDate::from_epoch_ms(100, 0),
                recorded_at_ms: 300,
                tag_key: Some("t".into()),
                tag_name: Some("温度".into()),
                connection_key: None,
                connection_name: None,
                level: None,
                value: Some(25.5),
                limit_value: Some(25.0),
                unit: Some("℃".into()),
                text: None,
                actor_uid: None,
                actor_name: None,
                voided: false,
                payload: Some(serde_json::json!({"a": 1})),
            },
            is_latest: false,
        };
        writer.write_rows(std::slice::from_ref(&row)).unwrap();
        row.record.seq = 7;
        row.record.revision = 2;
        row.record.voided = true;
        row.record.payload = None;
        row.record.value = None;
        row.is_latest = true;
        writer.write_rows(&[row]).unwrap();
        let written = writer.finish().unwrap();
        assert_eq!(written.rows, 2);
        assert_eq!(written.size, file.as_file().metadata().unwrap().len());
        assert_eq!(
            written.hash,
            sha256_hex_of(&mut file.reopen().unwrap()).unwrap()
        );
        let mut reader = ParquetRecordBatchReaderBuilder::try_new(file.reopen().unwrap())
            .unwrap()
            .build()
            .unwrap();
        let batch = reader.next().unwrap().unwrap();
        assert!(reader.next().is_none());
        assert_eq!(batch.num_columns(), 25);
        assert!(batch.column_by_name("internal_detail").is_none());
        let col = |name| batch.column_by_name(name).unwrap().as_any();
        assert_eq!(
            col("seq")
                .downcast_ref::<Int64Array>()
                .unwrap()
                .values()
                .as_ref(),
            &[4, 7]
        );
        assert_eq!(
            col("revision")
                .downcast_ref::<Int64Array>()
                .unwrap()
                .values()
                .as_ref(),
            &[1, 2]
        );
        for name in ["is_latest", "voided"] {
            let flags = col(name).downcast_ref::<BooleanArray>().unwrap();
            assert!(!flags.value(0));
            assert!(flags.value(1));
        }
        let strings = |name| col(name).downcast_ref::<StringArray>().unwrap();
        assert_eq!(strings("day").value(0), "19700101");
        assert_eq!(strings("tag_name").value(0), "温度");
        assert_eq!(strings("payload").value(0), r#"{"a":1}"#);
        assert!(strings("payload").is_null(1));
        let values = col("value").downcast_ref::<Float64Array>().unwrap();
        assert_eq!(values.value(0), 25.5);
        assert!(values.is_null(1));
    }
}
