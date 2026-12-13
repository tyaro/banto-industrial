//! 1 接続の発行順と MQTT のパケット ID の対応。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rumqttc::{AsyncClient, Event, MqttOptions, Outgoing, Packet, QoS};
use tokio::sync::{mpsc, watch};

use super::{valid_topic, ONLINE_PAYLOAD, OUTGOING_CHANNEL_CAPACITY, RECONNECT_POLL_BACKOFF_MS};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Submitted {
    SentToQueue,
    AlreadyQueued,
    Unavailable,
    InvalidTopic,
}

#[derive(Default)]
struct Queue {
    active: bool,
    submitted: VecDeque<Option<i64>>,
    tombstones: HashSet<i64>,
    inflight_deletions: HashMap<u16, i64>,
}

pub(super) struct Lane {
    client: AsyncClient,
    queue: Mutex<Queue>,
}

pub(super) struct Acknowledged {
    pub(super) lane: Arc<Lane>,
    pub(super) deletion_id: i64,
}

impl Lane {
    fn new(client: AsyncClient) -> Self {
        Self {
            client,
            queue: Mutex::new(Queue::default()),
        }
    }

    fn set_active(&self, value: bool) {
        self.queue.lock().expect("MQTT queue poisoned").active = value;
    }

    pub(super) fn submit(
        &self,
        topic: String,
        qos: QoS,
        payload: Vec<u8>,
        deletion: Option<i64>,
    ) -> Submitted {
        if !valid_topic(&topic) {
            return Submitted::InvalidTopic;
        }
        let mut queue = self.queue.lock().expect("MQTT queue poisoned");
        if !queue.active {
            return Submitted::Unavailable;
        }
        if deletion.is_some_and(|id| queue.tombstones.contains(&id)) {
            return Submitted::AlreadyQueued;
        }
        // 送信要求と対応表は同じロック下で同じ順に加える。
        // poll は止めない。要求キューが満杯なら次の評価で送り直す。
        if self.client.try_publish(topic, qos, true, payload).is_err() {
            return Submitted::Unavailable;
        }
        queue.submitted.push_back(deletion);
        if let Some(id) = deletion {
            queue.tombstones.insert(id);
        }
        Submitted::SentToQueue
    }

    fn sent(&self, pkid: u16) -> bool {
        let mut queue = self.queue.lock().expect("MQTT queue poisoned");
        match queue.submitted.pop_front() {
            Some(None) => true,
            Some(Some(id)) if pkid != 0 => queue.inflight_deletions.insert(pkid, id).is_none(),
            _ => false,
        }
    }

    fn acknowledged(&self, pkid: u16) -> Option<i64> {
        self.queue
            .lock()
            .expect("MQTT queue poisoned")
            .inflight_deletions
            .remove(&pkid)
    }

    pub(super) fn complete(&self, id: i64) {
        self.queue
            .lock()
            .expect("MQTT queue poisoned")
            .tombstones
            .remove(&id);
    }
}

/// 唯一の poll の所有者。失敗時は古い TCP 接続の要求を捨てる。未確認の削除を
/// rumqttc の再送に任せず、つなぎ直した後に DB から読み直す。古い値を再送して
/// 削除が取り消されたり、旧セッションの ACK を新しい送信と取り違えたりしない。
pub(super) async fn run(
    options: MqttOptions,
    connected: watch::Sender<bool>,
    current: watch::Sender<Option<Arc<Lane>>>,
    state_topic: String,
    qos: QoS,
    acknowledgments: mpsc::Sender<Acknowledged>,
) {
    loop {
        let (client, mut eventloop) = AsyncClient::new(options.clone(), OUTGOING_CHANNEL_CAPACITY);
        let lane = Arc::new(Lane::new(client));
        loop {
            match eventloop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    lane.set_active(true);
                    let _ = lane.submit(
                        state_topic.clone(),
                        qos,
                        ONLINE_PAYLOAD.as_bytes().to_vec(),
                        None,
                    );
                    connected.send_replace(true);
                    current.send_replace(Some(lane.clone()));
                }
                Ok(Event::Outgoing(Outgoing::Publish(pkid))) => {
                    // AwaitAck は packet id が空くのを待つだけ。実際の Publish
                    // を見た時点で対応させ、対応表が壊れたら DB を触らず切断する。
                    if !lane.sent(pkid) {
                        eprintln!("banto-hub: MQTT の発行順を追跡できません。再接続します");
                        break;
                    }
                }
                Ok(Event::Incoming(Packet::PubAck(ack))) => {
                    if let Some(deletion_id) = lane.acknowledged(ack.pkid) {
                        let item = Acknowledged {
                            lane: lane.clone(),
                            deletion_id,
                        };
                        if acknowledgments.try_send(item).is_err() {
                            // DB に行を残し、次の評価で同じ空の保持値を送り直す。
                            lane.complete(deletion_id);
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "banto-hub: MQTT イベントループでエラーが発生しました。再接続します: {err}"
                    );
                    break;
                }
            }
        }
        lane.set_active(false);
        current.send_replace(None);
        connected.send_replace(false);
        drop(eventloop);
        tokio::time::sleep(Duration::from_millis(RECONNECT_POLL_BACKOFF_MS)).await;
    }
}
