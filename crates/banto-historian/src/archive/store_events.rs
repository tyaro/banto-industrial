//! 締める処理が検知した後書きと失敗。印や巡回結果は出来事の記録の成否に依存させない。

use banto_tarchive::{sha256_hex_of, Manifest};
use banto_tstore::{Clock, LocalDate};
use serde_json::{json, Value};

use crate::events::{
    EventBody, EventCategory, EventStore, NewEvent, KIND_ARCHIVE_FAILED, KIND_ARCHIVE_REWRITTEN,
    LOCAL_PRODUCER,
};

#[derive(Clone, Copy)]
pub(super) struct StoreLog<'a> {
    pub(super) clock: &'a dyn Clock,
    pub(super) store: Option<&'a EventStore>,
}

pub(super) fn source_target(manifest: &Manifest) -> Value {
    json!({
        "day": manifest.source.date().to_string(),
        "source": manifest.source.file_name(),
        "file_id": manifest.source.file_id(),
        "generation": manifest.generation,
    })
}

pub(super) fn digest(text: &str) -> String {
    sha256_hex_of(&mut text.as_bytes()).expect("メモリの読み取り")
}

impl StoreLog<'_> {
    pub async fn rewritten(self, manifest: &Manifest) {
        let text = format!(
            "締めた日への書き込みを検知しました（{}、世代 {}）。時計を確認してください。",
            manifest.source.file_name(),
            manifest.generation
        );
        self.record(
            self.clock.now_ms(),
            KIND_ARCHIVE_REWRITTEN,
            text,
            source_target(manifest),
        )
        .await;
    }

    /// エラー文字列や置き場のパスを受け取らず、公開できる対象と処理の種類だけを残す。
    /// `target` は失敗箇所が変わっても同じ対象なら同じ値になる項目だけで構成する。
    pub async fn failed(self, stage: &str, subject: &str, target: Value) {
        let text = format!("{subject}の書き出しに失敗しました。次の巡回でやり直します。");
        // 同じ対象・段階の失敗は検知したローカル日ごとに 1 件。翌日も続けば改めて残す。
        let now = self.clock.now_ms();
        let detected_day = LocalDate::from_epoch_ms(now, self.clock.utc_offset_ms());
        self.record(
            now,
            KIND_ARCHIVE_FAILED,
            text,
            json!({
                "stage":stage, "target":target, "detected_day":detected_day.to_yyyymmdd()
            }),
        )
        .await;
    }

    async fn record(self, now: i64, kind: &str, text: String, payload: Value) {
        let Some(store) = self.store else { return };
        // 同じ元・世代を値と補正の両方で検知しても、失敗を何度やり直しても、初回の時刻で 1 件。
        let producer_event_id = format!("{kind}:{}", digest(&payload.to_string()));
        let mut body = EventBody::new(EventCategory::Store, kind, now);
        body.text = Some(text);
        body.payload = Some(payload);
        let event = NewEvent {
            producer: LOCAL_PRODUCER.into(),
            producer_event_id,
            body,
        };
        if let Err(err) = store.append_store_once(&event).await {
            eprintln!("banto: 締める処理の出来事 {kind} を記録できません: {err}");
        }
    }
}
