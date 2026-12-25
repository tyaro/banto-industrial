//! #1669 (docs/hub/write-sequence-design.md): write items strictly in the
//! caller's order, one driver call per item, and stop at the first item that
//! is not confirmed.
//!
//! The whole sequence is one [`Job`], so no other read or write of this
//! connection runs in between. One item per `write_batch` keeps a driver from
//! reordering or merging addresses. An optional [`SequenceGuard`] is read in
//! the same job before the first item. Nothing is ever retried.
//!
//! The caller's [`SendGate`] is asked right before every send, so permission
//! withdrawn midway keeps the remaining items off the wire.
//!
//! Every item is answered with what is known about it ([`SequenceItem`]):
//! an item that was never handed to the driver is `NotSent` with the reason,
//! never an [`ItemError`], so a caller cannot mistake it for a device answer.
//! That still holds when the broker task goes away mid-job: [`Reply`] sends
//! the progress made so far when it is dropped.
use std::sync::Arc;

use super::{
    bounded_job, oneshot, read_job_limit, target_changed, write_job_limit, BrokerError,
    BrokerHandle, ConnState, Duration, ItemError, Job, Session, TagSpec, Value, WriteExpectation,
    WriteItem, WriteTargetFingerprint,
};

/// Read `spec` from the device right before the first item and write only if
/// its raw value equals `expected`.
#[derive(Debug, Clone, PartialEq)]
pub struct SequenceGuard {
    pub spec: TagSpec,
    pub expected: Value,
}

/// Why a [`SendGate`] does not allow sending. This crate only passes it on.
#[derive(Debug, Clone, PartialEq)]
pub struct SendRefusal {
    pub code: &'static str,
    pub detail: String,
}

/// Asked in the broker task before anything is sent and right before each
/// write is sent. Must return at once.
pub type SendGate = Arc<dyn Fn() -> Result<(), SendRefusal> + Send + Sync>;

/// What is known about one item of a sequence.
#[derive(Debug, Clone, PartialEq)]
pub enum SequenceItem {
    /// The driver confirmed the write.
    Written,
    /// The driver answered with an error for this item. Not every
    /// [`ItemError`] means "not applied" (see its variants).
    Failed(ItemError),
    /// Handed to the driver, but the call ended without an answer for it
    /// (connection-fatal failure, or the broker task ended). It may have been
    /// applied.
    Unknown(BrokerError),
    /// Never handed to the driver.
    NotSent(NotSentReason),
}

/// Why nothing may be sent right now. Shared with `write_together`.
#[derive(Debug, Clone, PartialEq)]
pub enum SendBlock {
    /// The session belongs to another write target, or the catalog/run
    /// generation changed after the write was prepared.
    Changed(ItemError),
    /// The caller's [`SendGate`] no longer allows it.
    Refused(SendRefusal),
    /// No usable session, or the broker task is gone.
    Broker(BrokerError),
}

impl From<SendBlock> for NotSentReason {
    fn from(block: SendBlock) -> Self {
        match block {
            SendBlock::Changed(error) => Self::Changed(error),
            SendBlock::Refused(refusal) => Self::Refused(refusal),
            SendBlock::Broker(error) => Self::Broker(error),
        }
    }
}

/// Why the remaining items of a sequence were not sent.
#[derive(Debug, Clone, PartialEq)]
pub enum NotSentReason {
    /// The session belongs to another write target, or the catalog/run
    /// generation changed after the write was prepared.
    Changed(ItemError),
    /// The caller's [`SendGate`] no longer allows it.
    Refused(SendRefusal),
    /// No usable session, or the broker task is gone.
    Broker(BrokerError),
    /// The guard's device value differs.
    GuardMismatch { current: Value },
    /// The guard could not be read.
    GuardUnreadable(String),
    /// An earlier item failed or its result is unknown.
    EarlierItem,
}

/// The answer to the caller. Dropping it unfinished reports the progress.
struct Reply {
    sender: Option<oneshot::Sender<Vec<SequenceItem>>>,
    items: Vec<SequenceItem>,
}

impl Reply {
    /// Give every item from `from` on the same `reason`.
    fn not_sent(&mut self, from: usize, reason: NotSentReason) {
        for item in &mut self.items[from..] {
            *item = SequenceItem::NotSent(reason.clone());
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(std::mem::take(&mut self.items));
        }
    }
}

pub(super) struct Request {
    items: Vec<WriteItem>,
    guard: Option<SequenceGuard>,
    expected: WriteExpectation,
    gate: SendGate,
    reply: Reply,
}

impl BrokerHandle {
    /// Write `items` in this order as one job, stopping at the first one that
    /// is not confirmed. The answer has one [`SequenceItem`] per item, in
    /// order. Not on [`super::ReadOnlyHandle`]: it writes to the PLC.
    ///
    /// Same fail-fast-when-down policy and the same checks before the first
    /// send as [`Self::write_checked`]; the generation and `gate` are checked
    /// again before every item.
    pub async fn write_sequence(
        &self,
        items: Vec<WriteItem>,
        guard: Option<SequenceGuard>,
        expected: WriteExpectation,
        gate: SendGate,
    ) -> Vec<SequenceItem> {
        let gone = BrokerError::TaskGone {
            connection_id: self.connection_id,
        };
        let count = items.len();
        let (sender, result) = oneshot::channel();
        let request = Request {
            reply: Reply {
                sender: Some(sender),
                // Until the task runs the job, nothing has been sent.
                items: vec![SequenceItem::NotSent(NotSentReason::Broker(gone.clone())); count],
            },
            items,
            guard,
            expected,
            gate,
        };
        // A refused job is dropped here, and its reply says "not sent".
        let _ = self.tx.send(Job::WriteSequence(Box::new(request))).await;
        // `Reply` always answers; claim nothing if that ever breaks.
        result
            .await
            .unwrap_or_else(|_| vec![SequenceItem::Unknown(gone); count])
    }
}

impl Request {
    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn refuse(mut self, connection_id: i64) {
        self.reply
            .not_sent(0, NotSentReason::Changed(target_changed(connection_id)));
    }

    /// Returns whether the caller must drop the session.
    pub(super) async fn run(
        self,
        connection_id: i64,
        state: &mut ConnState,
        target: Option<&WriteTargetFingerprint>,
        response: Duration,
    ) -> bool {
        let Self {
            items,
            guard,
            expected,
            gate,
            mut reply,
        } = self;
        let session = match ready_session(connection_id, state, target, &expected, &gate) {
            Ok(session) => session,
            Err((block, fatal)) => {
                reply.not_sent(0, block.into());
                return fatal;
            }
        };
        if let Some(guard) = guard {
            let (refusal, fatal) = check_guard(session, &guard, response).await;
            if let Some(reason) = refusal {
                reply.not_sent(0, reason);
                return fatal || session.is_broken();
            }
        }
        for index in 0..items.len() {
            if let Err(block) = may_send(connection_id, &expected, &gate) {
                reply.not_sent(index, block.into());
                return session.is_broken();
            }
            if session.is_broken() {
                reply.not_sent(index, disconnected(connection_id).into());
                return true;
            }
            // Recorded before the call: if this task is aborted inside it,
            // the item may have been applied.
            reply.items[index] = SequenceItem::Unknown(BrokerError::TaskGone { connection_id });
            let result = bounded_job(
                write_job_limit(1, response),
                1,
                session.write_batch(&items[index..=index]),
            )
            .await;
            // `bounded_job` checked the count: exactly one result.
            let result = result.map(|mut results| results.remove(0));
            let (item, fatal) = match result {
                Ok(Ok(())) => {
                    reply.items[index] = SequenceItem::Written;
                    continue;
                }
                Ok(Err(error)) => (SequenceItem::Failed(error), session.is_broken()),
                Err(error) => (
                    SequenceItem::Unknown(BrokerError::ConnectionFailed {
                        connection_id,
                        reason: error.to_string(),
                    }),
                    true,
                ),
            };
            reply.items[index] = item;
            reply.not_sent(index + 1, NotSentReason::EarlierItem);
            return fatal;
        }
        session.is_broken()
    }
}

fn disconnected(connection_id: i64) -> SendBlock {
    SendBlock::Broker(BrokerError::Disconnected { connection_id })
}

/// The checks before anything is sent: the write target, [`may_send`], and a
/// usable session. `Err` also says whether the caller must drop the session.
pub(super) fn ready_session<'s>(
    connection_id: i64,
    state: &'s mut ConnState,
    target: Option<&WriteTargetFingerprint>,
    expected: &WriteExpectation,
    gate: &SendGate,
) -> Result<&'s mut dyn Session, (SendBlock, bool)> {
    if Some(&expected.target) != target {
        let changed = SendBlock::Changed(target_changed(connection_id));
        return Err((changed, false));
    }
    may_send(connection_id, expected, gate).map_err(|block| (block, false))?;
    match state {
        ConnState::Connected(session) if session.is_broken() => {
            Err((disconnected(connection_id), true))
        }
        ConnState::Connected(session) => Ok(session.as_mut()),
        _ => Err((disconnected(connection_id), false)),
    }
}

/// Whether the catalog/run generation is still the one the write was made for
/// and the caller still allows sending.
pub(super) fn may_send(
    connection_id: i64,
    expected: &WriteExpectation,
    gate: &SendGate,
) -> Result<(), SendBlock> {
    match &expected.generation {
        Some(generation) if !generation.is_current() => {
            Err(SendBlock::Changed(super::generation_changed(connection_id)))
        }
        _ => gate().map_err(SendBlock::Refused),
    }
}

/// `Some(reason)` if the guard does not allow the writes, and whether reading
/// it was connection-fatal.
async fn check_guard(
    session: &mut dyn Session,
    guard: &SequenceGuard,
    response: Duration,
) -> (Option<NotSentReason>, bool) {
    let read = bounded_job(
        read_job_limit(1, response),
        1,
        session.read_batch(std::slice::from_ref(&guard.spec)),
    )
    .await;
    match read.map(|mut results| results.remove(0)) {
        Ok(Ok(value)) if value == guard.expected => (None, false),
        Ok(Ok(current))
            if std::mem::discriminant(&current) == std::mem::discriminant(&guard.expected) =>
        {
            (Some(NotSentReason::GuardMismatch { current }), false)
        }
        Ok(Ok(_)) => (
            Some(NotSentReason::GuardUnreadable(
                "条件の値と種類の違う値が返りました".into(),
            )),
            false,
        ),
        Ok(Err(error)) => (
            Some(NotSentReason::GuardUnreadable(error.to_string())),
            false,
        ),
        Err(error) => (
            Some(NotSentReason::GuardUnreadable(error.to_string())),
            true,
        ),
    }
}
