//! #1583: one bounded job owns the session across all chunks. The caller
//! builds consecutive word addresses in device order. No chunk is retried.
use super::{
    check_word_specs, oneshot, watch, words_of, BrokerHandle, ConnState, DataType, Duration,
    FatalError, Instant, ItemError, Job, Session, TagKind, TagSpec, Value, WriteExpectation,
    WriteItem, WriteTargetFingerprint,
};
use std::{future::Future, pin::Pin};
use tokio::sync::OwnedSemaphorePermit;

const MAX_WORDS: usize = 8192;
const WRITE_CHUNK: usize = 960;
const READ_CHUNK: usize = 480;

/// Absolute deadlines include time spent waiting for the caller's hooks.
/// Sending () cancels the request. Dropping the sender alone does not.
pub struct WordLimits {
    pub expected: WriteExpectation,
    pub start_by: Instant,
    pub deadline: Instant,
    pub step: Duration,
    pub cancelled: oneshot::Receiver<()>,
    /// Optional synchronous liveness check immediately before each transfer.
    pub connected: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// Relative to the first requested word. The preflight hook may refuse
/// dispatch. A write's second hook records an already confirmed chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordStep {
    pub offset: usize,
    pub words: usize,
    pub confirmed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WordFailure {
    Invalid,
    Busy,
    Timeout,
    Cancelled,
    Changed,
    Disconnected,
    Rejected,
    Hook,
}

/// The rest of the input was not submitted to the driver.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WordProgress {
    pub confirmed: usize,
    pub unknown: usize,
    pub rejected: usize,
    pub failure: Option<WordFailure>,
}

enum Input {
    Read(Vec<TagSpec>),
    Write(Vec<WriteItem>),
}

type Hook = Box<dyn FnMut(WordStep) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send>;

#[derive(Default)]
struct Outcome {
    progress: WordProgress,
    values: Vec<u16>,
    // Keep this set across chunks, even if the outer deadline drops execute().
    driver_started: bool,
}

struct Reply {
    sender: Option<oneshot::Sender<Outcome>>,
    outcome: Outcome,
}

impl Reply {
    fn finish(&mut self, failure: Option<WordFailure>) {
        self.outcome.progress.failure = failure;
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(std::mem::take(&mut self.outcome));
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        // Task abort: retain the last confirmed prefix and the in-flight range.
        self.finish(Some(WordFailure::Disconnected));
    }
}

pub(super) struct Request {
    input: Input,
    limits: WordLimits,
    hook: Hook,
    status: watch::Receiver<super::BrokerConnectionStatus>,
    started: oneshot::Sender<()>,
    reply: Reply,
    _slot: OwnedSemaphorePermit,
}

impl BrokerHandle {
    /// Read consecutive U16 specs. A failed chunk discards all prior results.
    pub async fn read_word_block<F, Fut>(
        &self,
        specs: Vec<TagSpec>,
        limits: WordLimits,
        hook: F,
    ) -> Result<Vec<u16>, WordFailure>
    where
        F: FnMut(WordStep) -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        if !(1..=MAX_WORDS).contains(&specs.len()) || check_word_specs(&specs).is_err() {
            return Err(WordFailure::Invalid);
        }
        let outcome = self.submit_block(Input::Read(specs), limits, hook).await?;
        match outcome.progress.failure {
            Some(err) => Err(err),
            None => Ok(outcome.values),
        }
    }

    /// Write consecutive U16 items, with one check before and one progress
    /// callback after each confirmed chunk. Never queue a second block.
    pub async fn write_word_block<F, Fut>(
        &self,
        items: Vec<WriteItem>,
        limits: WordLimits,
        hook: F,
    ) -> WordProgress
    where
        F: FnMut(WordStep) -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        let result = if !(1..=MAX_WORDS).contains(&items.len()) || items.iter().any(|i| {
            !matches!(i.spec.kind, TagKind::Numeric(DataType::U16))
                || !matches!(i.value, Value::F64(n) if n.fract() == 0.0 && (0.0..=65535.0).contains(&n))
        }) {
            Err(WordFailure::Invalid)
        } else {
            self.submit_block(Input::Write(items), limits, hook).await
        };
        match result {
            Ok(outcome) => outcome.progress,
            Err(error) => WordProgress {
                failure: Some(error),
                ..Default::default()
            },
        }
    }

    async fn submit_block<F, Fut>(
        &self,
        input: Input,
        mut limits: WordLimits,
        mut hook: F,
    ) -> Result<Outcome, WordFailure>
    where
        F: FnMut(WordStep) -> Fut + Send + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        use WordFailure::*;
        let now = Instant::now();
        if limits.step.is_zero() {
            return Err(Invalid);
        }
        if limits.deadline <= now {
            return Err(Timeout);
        }
        limits.deadline = limits.deadline.min(now + Duration::from_secs(60));
        let start_by = limits
            .start_by
            .min(now + Duration::from_millis(100))
            .min(limits.deadline);
        if start_by <= now {
            return Err(Busy);
        }
        limits.start_by = start_by;
        // A reconnect between acceptance and dispatch invalidates the job,
        // even if the new connection has identical settings.
        let mut status = self.status_rx.clone();
        if *status.borrow_and_update() != super::BrokerConnectionStatus::Connected {
            return Err(Disconnected);
        }
        let slot = self
            .word_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Busy)?;
        let (started, mut ready) = oneshot::channel();
        let (sender, result) = oneshot::channel();
        let job = Request {
            input,
            limits,
            hook: Box::new(move |step| Box::pin(hook(step))),
            status,
            started,
            reply: Reply {
                sender: Some(sender),
                outcome: Outcome::default(),
            },
            _slot: slot,
        };
        self.tx
            .try_send(Job::WordBlock(Box::new(job)))
            .map_err(|e| match e {
                tokio::sync::mpsc::error::TrySendError::Closed(_) => Disconnected,
                tokio::sync::mpsc::error::TrySendError::Full(_) => Busy,
            })?;
        if tokio::time::timeout_at(start_by, &mut ready).await.is_err() {
            // Close before checking the racing send. The broker may only run
            // after a successful handoff, never after we have returned Busy.
            ready.close();
            if ready.try_recv().is_err() {
                return Err(Busy);
            }
        }
        result.await.map_err(|_| Disconnected)
    }
}

impl Request {
    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn refuse(mut self) {
        self.reply.finish(Some(WordFailure::Changed));
    }

    pub(super) async fn run(
        self,
        state: &mut ConnState,
        target: Option<&WriteTargetFingerprint>,
        mut shutdown: watch::Receiver<bool>,
        mut stop: watch::Receiver<bool>,
    ) -> bool {
        use WordFailure::*;
        let Self {
            input,
            mut limits,
            mut hook,
            status,
            started,
            mut reply,
            _slot,
        } = self;
        if Instant::now() >= limits.start_by || started.send(()).is_err() {
            reply.finish(Some(Busy));
            return false;
        }
        let ConnState::Connected(session) = state else {
            reply.finish(Some(Disconnected));
            return false;
        };
        if !matches!(status.has_changed(), Ok(false)) || target != Some(&limits.expected.target) {
            reply.finish(Some(Changed));
            return false;
        }
        let sender = reply.sender.as_mut().expect("reply before completion");
        let result = tokio::select! {
            biased;
            _=shutdown.changed()=>Err(Cancelled),
            _=stop.changed()=>Err(Cancelled),
            _=sender.closed()=>Err(Cancelled),
            Ok(())=&mut limits.cancelled=>Err(Cancelled),
            _=tokio::time::sleep_until(limits.deadline)=>Err(Timeout),
            result=execute(session.as_mut(),input,|| {
                if limits.connected.as_ref().is_some_and(|alive| !alive()) {
                    return Err(Cancelled);
                }
                check(&limits.expected,limits.deadline)
            },limits.deadline,limits.step,&mut hook,&mut reply.outcome)=>result,
        };
        // #1596: only an expiry before the first driver call is known to have
        // left the session untouched. This covers both preflight and select!.
        let fatal = matches!(result, Err(Cancelled | Disconnected))
            || (matches!(result, Err(Timeout)) && reply.outcome.driver_started);
        // Release the hooks' reservation and the block slot before waking a
        // caller that may immediately submit another request.
        drop(hook);
        drop(_slot);
        reply.finish(result.err());
        fatal
    }
}

fn check(expected: &WriteExpectation, deadline: Instant) -> Result<(), WordFailure> {
    if Instant::now() >= deadline {
        return Err(WordFailure::Timeout);
    }
    if expected
        .generation
        .as_ref()
        .is_some_and(|g| !g.is_current())
    {
        return Err(WordFailure::Changed);
    }
    Ok(())
}

async fn transfer<T>(
    deadline: Instant,
    step: Duration,
    expected: usize,
    io: impl Future<Output = Result<Vec<T>, FatalError>>,
) -> Result<Vec<T>, WordFailure> {
    let end = deadline.min(Instant::now() + step.min(Duration::from_secs(60)));
    match tokio::time::timeout_at(end, io).await {
        Ok(Ok(values)) if values.len() == expected => Ok(values),
        Err(_) | Ok(Err(FatalError::Timeout)) => Err(WordFailure::Timeout),
        _ => Err(WordFailure::Disconnected),
    }
}

async fn execute(
    session: &mut dyn Session,
    input: Input,
    preflight: impl Fn() -> Result<(), WordFailure> + Send,
    deadline: Instant,
    step: Duration,
    hook: &mut Hook,
    outcome: &mut Outcome,
) -> Result<(), WordFailure> {
    use WordFailure::*;
    let (total, chunk) = match &input {
        Input::Write(items) => (items.len(), WRITE_CHUNK),
        Input::Read(specs) => (specs.len(), READ_CHUNK),
    };
    for offset in (0..total).step_by(chunk) {
        // Even an immediately ready driver must yield to cancellation before
        // the next chunk. Recheck the generation after the asynchronous hook.
        tokio::task::yield_now().await;
        let words = chunk.min(total - offset);
        let before = WordStep {
            offset,
            words,
            confirmed: false,
        };
        preflight()?;
        if !hook(before).await {
            return Err(Hook);
        }
        tokio::task::yield_now().await;
        preflight()?;
        let range = offset..offset + words;
        outcome.driver_started = true;
        match &input {
            Input::Read(specs) => {
                let results =
                    transfer(deadline, step, words, session.read_batch(&specs[range])).await?;
                outcome
                    .values
                    .extend(words_of(words, results).map_err(|_| Rejected)?);
            }
            Input::Write(items) => {
                let progress = &mut outcome.progress;
                progress.unknown = words;
                let results =
                    transfer(deadline, step, words, session.write_batch(&items[range])).await?;
                if results.iter().all(|r| {
                    matches!(
                        r,
                        Err(ItemError::Device(_)
                            | ItemError::Rejected(_)
                            | ItemError::Unsupported(_))
                    )
                }) {
                    progress.unknown = 0;
                    progress.rejected = words;
                    return Err(Rejected);
                }
                // A single contiguous chunk is expected to have a uniform
                // reply. Mixed or indeterminate results cannot certify it.
                if results.iter().any(Result::is_err) {
                    return Err(Disconnected);
                }
                progress.unknown = 0;
                progress.confirmed += words;
                if !hook(WordStep {
                    confirmed: true,
                    ..before
                })
                .await
                {
                    return Err(Hook);
                }
            }
        }
    }
    Ok(())
}
