//! #1668 (docs/hub/write-together-design.md): write items with one write
//! request to the device, or write nothing.
//!
//! The whole write is one [`Job`], so nothing else of this connection runs
//! between the driver's read, write and read-back. Nothing is ever retried.
//!
//! The answer is one [`TogetherOutcome`] for all items. Its dividing line is
//! the driver's `may_write` question, asked right before the write request:
//! the generation and the caller's [`SendGate`] are checked again there, and
//! once it was answered `true` only the driver can say that nothing is
//! uncertain. That still holds when the broker task goes away mid-job:
//! [`Reply`] sends what is known when it is dropped.

use super::sequence::{may_send, ready_session, SendBlock};
use super::{
    oneshot, write_job_limit, BrokerError, BrokerHandle, ConnState, Duration, FatalError,
    ItemError, Job, SendGate, TogetherWrite, WriteExpectation, WriteItem, WriteTargetFingerprint,
};

/// What is known about a whole write-together.
#[derive(Debug, Clone, PartialEq)]
pub enum TogetherOutcome {
    /// The device accepted the write, and what the driver read back agreed.
    Written,
    /// The write request was, or may have been, sent, and is not known to
    /// have succeeded. Some or all of the values may be in the device.
    Uncertain(TogetherDoubt),
    /// The driver refused the items without sending the write: one error per
    /// item, in order.
    Rejected(Vec<ItemError>),
    /// The write request was not sent.
    NotSent(TogetherNotSent),
}

/// Why the effect of a write-together is not known.
#[derive(Debug, Clone, PartialEq)]
pub enum TogetherDoubt {
    /// The device answered an error, or the read-back failed or disagreed.
    Device(ItemError),
    /// There is no answer (connection-fatal failure, or the task ended).
    NoAnswer(BrokerError),
}

/// Why a write-together was not sent, when no item is to blame.
#[derive(Debug, Clone, PartialEq)]
pub enum TogetherNotSent {
    Blocked(SendBlock),
    /// The items do not fit in one write request.
    NotOneRequest,
    /// The driver has no such contract.
    Unsupported,
}

/// The answer to the caller. Dropping it unfinished reports what is known.
struct Reply {
    sender: Option<oneshot::Sender<TogetherOutcome>>,
    outcome: TogetherOutcome,
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(self.outcome.clone());
        }
    }
}

pub(super) struct Request {
    items: Vec<WriteItem>,
    expected: WriteExpectation,
    gate: SendGate,
    reply: Reply,
}

impl BrokerHandle {
    /// Write `items` as one job with one write request to the device, or
    /// write nothing. Not on [`super::ReadOnlyHandle`]: it writes to the PLC.
    ///
    /// Same fail-fast-when-down policy and the same first checks as
    /// [`Self::write_sequence`]; the generation and `gate` are checked again
    /// right before the write request is sent.
    pub async fn write_together(
        &self,
        items: Vec<WriteItem>,
        expected: WriteExpectation,
        gate: SendGate,
    ) -> TogetherOutcome {
        let gone = BrokerError::TaskGone {
            connection_id: self.connection_id,
        };
        let (sender, result) = oneshot::channel();
        let request = Request {
            items,
            expected,
            gate,
            reply: Reply {
                sender: Some(sender),
                // Until the driver asks to write, nothing has been sent.
                outcome: not_sent(gone.clone()),
            },
        };
        // A refused job is dropped here, and its reply says "not sent".
        let _ = self.tx.send(Job::WriteTogether(Box::new(request))).await;
        // `Reply` always answers; claim nothing if that ever breaks.
        result
            .await
            .unwrap_or(TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(gone)))
    }
}

impl Request {
    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn refuse(mut self, connection_id: i64) {
        self.reply.outcome = blocked(SendBlock::Changed(super::target_changed(connection_id)));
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
            expected,
            gate,
            mut reply,
        } = self;
        let session = match ready_session(connection_id, state, target, &expected, &gate) {
            Ok(session) => session,
            Err((block, fatal)) => {
                reply.outcome = blocked(block);
                return fatal;
            }
        };

        let gone = BrokerError::TaskGone { connection_id };
        let mut sent = false;
        let mut held = None;
        let mut may_write = || match may_send(connection_id, &expected, &gate) {
            Ok(()) => {
                sent = true;
                // Recorded before the driver sends: if this task is aborted
                // from here on, the write may have been applied.
                reply.outcome = TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(gone.clone()));
                true
            }
            Err(block) => {
                held = Some(block);
                false
            }
        };
        let answer = tokio::time::timeout(
            write_job_limit(items.len(), response),
            session.write_batch_together(&items, &mut may_write),
        )
        .await
        .unwrap_or(Err(FatalError::Timeout));

        let (outcome, fatal) = match (answer, sent, held) {
            (Ok(Some(TogetherWrite::Written)), ..) => (TogetherOutcome::Written, false),
            (Ok(Some(TogetherWrite::Uncertain(error))), ..) => (
                TogetherOutcome::Uncertain(TogetherDoubt::Device(error)),
                false,
            ),
            (Ok(Some(TogetherWrite::Held)), false, Some(block)) => (blocked(block), false),
            (Ok(Some(TogetherWrite::Rejected(errors))), false, _)
                if errors.len() == items.len() =>
            {
                (TogetherOutcome::Rejected(errors), false)
            }
            (Ok(Some(TogetherWrite::NotOneRequest)), false, _) => (
                TogetherOutcome::NotSent(TogetherNotSent::NotOneRequest),
                false,
            ),
            (Ok(None), false, _) => (
                TogetherOutcome::NotSent(TogetherNotSent::Unsupported),
                false,
            ),
            // Connection-fatal, or an answer that breaks the contract (e.g. a
            // wrong count, or "not sent" after `may_write` said yes).
            (answer, sent, _) => {
                let error = answer.err().unwrap_or_else(|| {
                    FatalError::Protocol(
                        "1 回の要求での書き込みに対するドライバの答えが契約と合いません".into(),
                    )
                });
                let error = BrokerError::ConnectionFailed {
                    connection_id,
                    reason: error.to_string(),
                };
                let outcome = if sent {
                    TogetherOutcome::Uncertain(TogetherDoubt::NoAnswer(error))
                } else {
                    not_sent(error)
                };
                (outcome, true)
            }
        };
        reply.outcome = outcome;
        fatal || session.is_broken()
    }
}

fn blocked(block: SendBlock) -> TogetherOutcome {
    TogetherOutcome::NotSent(TogetherNotSent::Blocked(block))
}

fn not_sent(error: BrokerError) -> TogetherOutcome {
    blocked(SendBlock::Broker(error))
}
