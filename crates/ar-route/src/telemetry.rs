//! Correlated, payload-free telemetry for one router attempt chain.
//!
//! Only the router knows chain position, retry kind, and classifier verdict.
//! Persistence and exposition live in other crates. Offsets share one monotonic
//! chain start; no prompt, response body, credential, or raw provider error is
//! retained here.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::contract::{ProviderId, Strng};

/// The configuration lane a chain leg came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChainTargetRole {
    /// A member of the combo's `targets:` list.
    #[default]
    Target,
    /// A member appended from the combo's `pool:` bench.
    Pool,
}

impl ChainTargetRole {
    /// Stable persistence label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Pool => "pool",
        }
    }
}

/// Why one actual upstream call was dispatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchKind {
    /// First call to a chain target.
    Target,
    /// Sibling credential on the same target.
    CredentialRetry,
    /// Short-hint 429 retry on the same target.
    IntraRetry,
    /// Unsupported request field removed before re-asking.
    FieldDowngrade,
    /// Speculative sibling call.
    Hedge,
}

impl DispatchKind {
    /// Stable persistence label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::CredentialRetry => "credential_retry",
            Self::IntraRetry => "intra_retry",
            Self::FieldDowngrade => "field_downgrade",
            Self::Hedge => "hedge",
        }
    }
}

/// Router verdict for one actual upstream call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    /// Call started but has no terminal verdict yet.
    Pending,
    /// Attempt loop accepted this response.
    Succeeded,
    /// Attempt loop rejected this response.
    Failed,
    /// Call ended without an accepted provider verdict.
    Aborted,
    /// No HTTP response arrived because transport failed.
    TransportError,
    /// Client disconnected; not a provider failure.
    ClientAborted,
    /// A later same-target call superseded this response.
    Superseded,
    /// A speculative call lost to its sibling.
    HedgeAbandoned,
}

impl DispatchOutcome {
    /// Stable persistence label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Aborted => "aborted",
            Self::TransportError => "transport_error",
            Self::ClientAborted => "client_aborted",
            Self::Superseded => "superseded",
            Self::HedgeAbandoned => "hedge_abandoned",
        }
    }

    /// Whether this is a terminal provider-target verdict for reliability accounting.
    #[must_use]
    pub const fn is_terminal_target_verdict(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::TransportError)
    }
}

/// Terminal outcome of one attempt-chain invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChainOutcome {
    /// A target returned an accepted response.
    Succeeded,
    /// The chain ended throttled or with a spent allowance.
    Retry,
    /// The chain exhausted with non-rate-limit failures.
    Failover,
    /// Routing stopped without an accepted response.
    Aborted,
}

impl ChainOutcome {
    /// Stable persistence label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Retry => "retry",
            Self::Failover => "failover",
            Self::Aborted => "aborted",
        }
    }
}

/// Payload-free facts about one actual `Executor::call`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchRecord {
    /// Request correlation id echoed by the HTTP layer.
    pub trace_id: Strng,
    /// Unique id for this attempt-chain invocation.
    pub chain_id: Strng,
    /// One-based sequence across all calls, including retries and hedges.
    pub dispatch_seq: u64,
    /// One-based chain-attempt number; same-target retries share it.
    pub chain_attempt: u16,
    /// Zero-based position in the ordered chain.
    pub target_index: usize,
    /// Whether this leg came from `targets:` or `pool:`.
    pub role: ChainTargetRole,
    /// Why this call was dispatched.
    pub kind: DispatchKind,
    /// Provider attempted.
    pub provider: ProviderId,
    /// Provider-local model attempted.
    pub model: Strng,
    /// Microseconds from chain start until this call began.
    pub started_us: u64,
    /// Microseconds until upstream headers were observed, when instrumented.
    pub headers_us: Option<u64>,
    /// Microseconds until `Executor::call` returned or failed.
    pub response_us: Option<u64>,
    /// Microseconds until the first upstream body chunk was polled.
    pub first_byte_us: Option<u64>,
    /// Microseconds until the upstream body stream ended.
    pub completed_us: Option<u64>,
    /// Microseconds until an unfinished upstream body stream was dropped.
    pub dropped_us: Option<u64>,
    /// Router verdict for this call.
    pub outcome: DispatchOutcome,
    /// Upstream HTTP status, or 502 for transport failure.
    pub status: Option<u16>,
    /// Stable classifier rule, never raw provider text.
    pub classifier_rule: Option<&'static str>,
}

/// Payload-free terminal facts about one attempt-chain invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainRecord {
    /// Request correlation id echoed by the HTTP layer.
    pub trace_id: Strng,
    /// Unique id for this attempt-chain invocation.
    pub chain_id: Strng,
    /// Client-facing combo or model id.
    pub requested_model: Strng,
    /// Unix milliseconds when the chain started.
    pub wall_started_unix_ms: i64,
    /// Microseconds from chain start until terminal router outcome.
    pub ended_us: Option<u64>,
    /// Terminal router outcome.
    pub outcome: Option<ChainOutcome>,
    /// Chain targets dispatched, excluding same-target retries.
    pub attempts: u16,
    /// Actual upstream calls, including retries and hedges.
    pub dispatches: u64,
    /// Dispatch that supplied the accepted response, when one exists.
    pub serving_dispatch_seq: Option<u64>,
    /// Zero-based chain position of the serving target.
    pub serving_target_index: Option<usize>,
    /// Terminal HTTP status, when one exists.
    pub status: Option<u16>,
    /// Serving or final attempted provider.
    pub provider: Option<ProviderId>,
    /// Serving model, or final attempted model on failure.
    pub model: Option<Strng>,
    /// Stable final classifier rule, when one exists.
    pub classifier_rule: Option<&'static str>,
}

/// Immutable snapshot suitable for persistence and metrics conversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetrySnapshot {
    /// Terminal chain facts.
    pub chain: ChainRecord,
    /// Every actual call started by this chain, in dispatch order.
    pub dispatches: Vec<DispatchRecord>,
}

#[derive(Debug)]
struct State {
    chain: ChainRecord,
    dispatches: Vec<DispatchRecord>,
}

#[derive(Debug)]
struct Shared {
    started: Instant,
    next_dispatch: AtomicU64,
    state: Mutex<State>,
}

/// Cloneable correlation context for one attempt-chain invocation.
///
/// A deferred or healing re-ask must create a fresh context and `chain_id`.
#[derive(Clone, Debug)]
pub struct AttemptTelemetry {
    shared: Arc<Shared>,
}

impl AttemptTelemetry {
    /// Starts a chain and captures monotonic and wall clocks.
    #[must_use]
    pub fn new(
        trace_id: impl AsRef<str>,
        chain_id: impl AsRef<str>,
        requested_model: impl AsRef<str>,
    ) -> Self {
        let wall_started_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        Self {
            shared: Arc::new(Shared {
                started: Instant::now(),
                next_dispatch: AtomicU64::new(1),
                state: Mutex::new(State {
                    chain: ChainRecord {
                        trace_id: Strng::from(bounded(trace_id.as_ref(), 64)),
                        chain_id: Strng::from(bounded(chain_id.as_ref(), 64)),
                        requested_model: Strng::from(bounded(requested_model.as_ref(), 160)),
                        wall_started_unix_ms,
                        ended_us: None,
                        outcome: None,
                        attempts: 0,
                        dispatches: 0,
                        serving_dispatch_seq: None,
                        serving_target_index: None,
                        status: None,
                        provider: None,
                        model: None,
                        classifier_rule: None,
                    },
                    dispatches: Vec::new(),
                }),
            }),
        }
    }

    /// Returns the request correlation id.
    #[must_use]
    pub fn trace_id(&self) -> Strng {
        self.lock().chain.trace_id.clone()
    }

    /// Returns the unique attempt-chain id.
    #[must_use]
    pub fn chain_id(&self) -> Strng {
        self.lock().chain.chain_id.clone()
    }

    /// Takes a consistent snapshot of chain and dispatch facts.
    #[must_use]
    pub fn snapshot(&self) -> TelemetrySnapshot {
        let state = self.lock();
        let mut dispatches = state.dispatches.clone();
        dispatches.sort_by_key(|dispatch| dispatch.dispatch_seq);
        TelemetrySnapshot {
            chain: state.chain.clone(),
            dispatches,
        }
    }

    /// Marks a monotonic phase instant as an offset from this chain's start.
    #[must_use]
    pub fn offset_at(&self, at: Instant) -> Option<u64> {
        at.checked_duration_since(self.shared.started).map(micros)
    }

    /// Current monotonic offset from chain start.
    #[must_use]
    pub fn offset(&self) -> u64 {
        micros(self.shared.started.elapsed())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.shared.state)
    }

    pub(crate) fn start(
        &self,
        chain_attempt: u16,
        target_index: usize,
        role: ChainTargetRole,
        kind: DispatchKind,
        provider: &ProviderId,
        model: &str,
    ) -> DispatchTicket {
        let seq = self.shared.next_dispatch.fetch_add(1, Ordering::Relaxed);
        let started_us = self.offset();
        let mut state = self.lock();
        state.chain.dispatches = state.chain.dispatches.saturating_add(1);
        let trace_id = state.chain.trace_id.clone();
        let chain_id = state.chain.chain_id.clone();
        state.dispatches.push(DispatchRecord {
            trace_id,
            chain_id,
            dispatch_seq: seq,
            chain_attempt,
            target_index,
            role,
            kind,
            provider: provider.clone(),
            model: Strng::from(bounded(model, 160)),
            started_us,
            headers_us: None,
            response_us: None,
            first_byte_us: None,
            completed_us: None,
            dropped_us: None,
            outcome: DispatchOutcome::Pending,
            status: None,
            classifier_rule: None,
        });
        drop(state);
        DispatchTicket {
            telemetry: self.clone(),
            seq,
        }
    }

    fn with_dispatch(&self, seq: u64, update: impl FnOnce(&mut DispatchRecord, u64)) {
        let offset = self.offset();
        let mut state = self.lock();
        if let Some(record) = state.dispatches.iter_mut().find(|r| r.dispatch_seq == seq) {
            update(record, offset);
        }
    }

    pub(crate) fn complete(
        &self,
        result: &Result<crate::attempt::AttemptOutcome, crate::RouteError>,
    ) {
        match result {
            Ok(outcome) => self.complete_inner(Some(outcome), None),
            Err(error) => {
                self.complete_inner(None, Some((Some(error.status().as_u16()), "route_error")))
            }
        }
    }

    /// Marks an observed chain cancelled when its owning future is abandoned.
    /// Subsequent terminal completion is ignored, preserving one final outcome.
    pub fn cancel(&self) {
        self.cancelled();
    }

    pub(crate) fn cancelled(&self) {
        self.complete_inner(None, Some((None, "attempt_loop_cancelled")));
    }

    /// Completes a chain containing one direct dispatch, without running an attempt loop.
    pub fn complete_direct(
        &self,
        provider: &ProviderId,
        model: &str,
        result: &Result<crate::contract::Upstream, crate::contract::ExecError>,
    ) {
        let mut state = self.lock();
        if state.chain.outcome.is_some() {
            return;
        }
        state.chain.ended_us = Some(self.offset());
        state.chain.attempts = 1;
        state.chain.provider = Some(provider.clone());
        state.chain.model = Some(Strng::from(bounded(model, 160)));
        match result {
            Ok(upstream) if upstream.status.is_success() => {
                state.chain.outcome = Some(ChainOutcome::Succeeded);
                state.chain.status = Some(upstream.status.as_u16());
            }
            Ok(upstream) => {
                state.chain.outcome = Some(ChainOutcome::Failover);
                state.chain.status = Some(upstream.status.as_u16());
            }
            Err(crate::contract::ExecError::Aborted) => {
                state.chain.outcome = Some(ChainOutcome::Aborted);
                state.chain.status = Some(499);
                state.chain.classifier_rule = Some("client_disconnected");
            }
            Err(_) => {
                state.chain.outcome = Some(ChainOutcome::Failover);
                state.chain.status = Some(502);
                state.chain.classifier_rule = Some("transport_error");
            }
        }
    }

    fn complete_inner(
        &self,
        outcome: Option<&crate::attempt::AttemptOutcome>,
        aborted: Option<(Option<u16>, &'static str)>,
    ) {
        let mut state = self.lock();
        if state.chain.outcome.is_some() {
            return;
        }
        for dispatch in &mut state.dispatches {
            if dispatch.outcome == DispatchOutcome::Pending {
                dispatch.outcome = DispatchOutcome::Aborted;
                dispatch.classifier_rule = Some("chain_ended_before_verdict");
                let offset = self.offset();
                if dispatch.response_us.is_none() {
                    dispatch.response_us = Some(offset);
                }
                if dispatch.completed_us.is_none() {
                    dispatch.dropped_us = Some(offset);
                }
            }
        }
        state.chain.ended_us = Some(self.offset());
        match (outcome, aborted) {
            (Some(outcome), None) => {
                let diagnostic = outcome.diagnostic();
                state.chain.outcome = Some(match outcome {
                    crate::attempt::AttemptOutcome::Succeeded { .. } => ChainOutcome::Succeeded,
                    crate::attempt::AttemptOutcome::Retry { .. } => ChainOutcome::Retry,
                    crate::attempt::AttemptOutcome::Failover { .. } => ChainOutcome::Failover,
                    crate::attempt::AttemptOutcome::Abort(_) => ChainOutcome::Aborted,
                });
                state.chain.attempts = outcome.attempts();
                state.chain.status = Some(outcome.status().as_u16());
                let serving = state.chain.serving_dispatch_seq.and_then(|seq| {
                    state
                        .dispatches
                        .iter()
                        .find(|dispatch| dispatch.dispatch_seq == seq)
                        .cloned()
                });
                state.chain.provider = serving
                    .as_ref()
                    .map(|dispatch| dispatch.provider.clone())
                    .or_else(|| outcome.provider().cloned());
                state.chain.model = serving
                    .as_ref()
                    .map(|dispatch| dispatch.model.clone())
                    .or_else(|| outcome.serving_model().map(Strng::from))
                    .or_else(|| diagnostic.map(|d| d.model.clone()));
                state.chain.classifier_rule = diagnostic.map(|d| d.rule);
            }
            (None, Some((status, rule))) => {
                state.chain.outcome = Some(ChainOutcome::Aborted);
                state.chain.status = status;
                state.chain.classifier_rule = Some(rule);
            }
            (Some(_), Some(_)) | (None, None) => unreachable!("one terminal result is required"),
        }
    }
}

/// Finalizes an observed chain if its future is cancelled before returning.
pub(crate) struct ChainFinalizer {
    telemetry: AttemptTelemetry,
    armed: bool,
}

impl ChainFinalizer {
    pub(crate) fn new(telemetry: AttemptTelemetry) -> Self {
        Self {
            telemetry,
            armed: true,
        }
    }

    pub(crate) fn responded(&mut self) {
        self.armed = false;
    }
}

impl Drop for ChainFinalizer {
    fn drop(&mut self) {
        if self.armed {
            self.telemetry.cancelled();
        }
    }
}

/// Identity of one dispatch, used only by route/server instrumentation.
#[derive(Clone, Debug)]
pub struct DispatchTicket {
    telemetry: AttemptTelemetry,
    seq: u64,
}

impl DispatchTicket {
    /// One-based dispatch sequence within the chain.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Records upstream header arrival at a monotonic instant.
    pub fn headers(&self, at: Instant) {
        let offset = self.telemetry.offset_at(at);
        self.telemetry.with_dispatch(self.seq, |record, _| {
            record.headers_us = offset;
        });
    }

    /// Records the executor's return status.
    pub(crate) fn response(&self, status: u16) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            record.status = Some(status);
            record.response_us = Some(offset);
        });
    }

    /// Records the attempt loop's verdict for this call.
    pub(crate) fn finish(
        &self,
        outcome: DispatchOutcome,
        status: u16,
        classifier_rule: Option<&'static str>,
    ) {
        let offset = self.telemetry.offset();
        let mut state = self.telemetry.lock();
        let Some(record) = state
            .dispatches
            .iter_mut()
            .find(|record| record.dispatch_seq == self.seq)
        else {
            return;
        };
        if matches!(
            record.outcome,
            DispatchOutcome::Superseded | DispatchOutcome::HedgeAbandoned
        ) {
            return;
        }
        let was_pending = record.outcome == DispatchOutcome::Pending;
        let target_index = record.target_index;
        {
            let record = &mut *record;
            record.outcome = outcome;
            record.status = Some(status);
            record.classifier_rule = classifier_rule;
            if record.response_us.is_none() {
                record.response_us = Some(offset);
            }
        }
        if was_pending && outcome == DispatchOutcome::Succeeded {
            state.chain.serving_dispatch_seq = Some(self.seq);
            state.chain.serving_target_index = Some(target_index);
        }
    }

    /// Marks this call replaced by a later same-target retry.
    pub(crate) fn superseded(&self) {
        self.telemetry.with_dispatch(self.seq, |record, _| {
            if matches!(
                record.outcome,
                DispatchOutcome::Pending
                    | DispatchOutcome::Failed
                    | DispatchOutcome::TransportError
            ) {
                record.outcome = DispatchOutcome::Superseded;
                record.classifier_rule = Some("superseded_by_retry");
            }
        });
    }

    pub(crate) fn aborted(&self) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            if record.response_us.is_none() {
                record.response_us = Some(offset);
                record.dropped_us = Some(offset);
            }
            if record.outcome == DispatchOutcome::Pending {
                record.outcome = DispatchOutcome::Aborted;
                record.classifier_rule = Some("call_dropped");
            }
        });
    }

    /// Marks this speculative call abandoned after its sibling won.
    pub(crate) fn hedge_abandoned(&self) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            if record.response_us.is_none() {
                record.response_us = Some(offset);
                record.dropped_us = Some(offset);
            }
            if matches!(
                record.outcome,
                DispatchOutcome::Pending | DispatchOutcome::Aborted
            ) {
                record.outcome = DispatchOutcome::HedgeAbandoned;
                record.classifier_rule = Some("sibling_hedge_won");
            }
        });
    }

    fn first_byte(&self) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            if record.first_byte_us.is_none() {
                record.first_byte_us = Some(offset);
            }
        });
    }

    fn completed(&self) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            record.completed_us = Some(offset);
            record.dropped_us = None;
        });
    }

    fn dropped(&self) {
        self.telemetry.with_dispatch(self.seq, |record, offset| {
            if record.completed_us.is_none() {
                record.dropped_us = Some(offset);
                if record.outcome == DispatchOutcome::Pending {
                    record.outcome = DispatchOutcome::Aborted;
                }
            }
        });
    }

    /// Wraps a body stream to record first-byte, completion, and drop times.
    #[must_use]
    pub fn wrap_stream(
        &self,
        stream: crate::contract::ChunkStream,
    ) -> crate::contract::ChunkStream {
        Box::pin(TelemetryStream {
            inner: stream,
            ticket: self.clone(),
            ended: false,
        })
    }
}

/// Result and ticket from one observed dispatch.
pub(crate) struct ObservedDispatch {
    pub(crate) result: Result<crate::contract::Upstream, crate::contract::ExecError>,
    pub(crate) ticket: Option<DispatchTicket>,
}

/// The outcome recorded when an in-flight call future is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropOutcome {
    Aborted,
    HedgeAbandoned,
}

/// Marks an in-flight call when its future is cancelled.
pub(crate) struct DispatchCallGuard {
    ticket: DispatchTicket,
    outcome: DropOutcome,
    armed: bool,
}

impl DispatchCallGuard {
    pub(crate) fn new(ticket: DispatchTicket, outcome: DropOutcome) -> Self {
        Self {
            ticket,
            outcome,
            armed: true,
        }
    }

    pub(crate) fn responded(&mut self) {
        self.armed = false;
    }
}

impl Drop for DispatchCallGuard {
    fn drop(&mut self) {
        if self.armed {
            match self.outcome {
                DropOutcome::Aborted => self.ticket.aborted(),
                DropOutcome::HedgeAbandoned => self.ticket.hedge_abandoned(),
            }
        }
    }
}

tokio::task_local! {
    static CURRENT_DISPATCH: DispatchTicket;
}

/// Runs one executor call with its dispatch ticket available to the executor.
pub(crate) async fn observe_dispatch<F: Future>(ticket: DispatchTicket, future: F) -> F::Output {
    CURRENT_DISPATCH.scope(ticket, future).await
}

/// Records header arrival for the dispatch currently executing on this task.
///
/// Executors call this immediately after response headers become available.
/// Outside an observed dispatch it is a no-op.
pub fn record_upstream_headers() {
    let _ = CURRENT_DISPATCH.try_with(|ticket| ticket.headers(Instant::now()));
}

struct TelemetryStream {
    inner: crate::contract::ChunkStream,
    ticket: DispatchTicket,
    ended: bool,
}

impl futures::Stream for TelemetryStream {
    type Item = bytes::Bytes;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            std::task::Poll::Ready(Some(chunk)) => {
                self.ticket.first_byte();
                std::task::Poll::Ready(Some(chunk))
            }
            std::task::Poll::Ready(None) => {
                self.ended = true;
                self.ticket.completed();
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl Drop for TelemetryStream {
    fn drop(&mut self) {
        if !self.ended {
            self.ticket.dropped();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn bounded(value: &str, max_chars: usize) -> &str {
    value
        .char_indices()
        .nth(max_chars)
        .map_or(value, |(index, _)| &value[..index])
}

#[cfg(test)]
mod tests {
    use super::{AttemptTelemetry, ChainTargetRole, DispatchKind, DispatchOutcome};
    use crate::contract::ProviderId;

    #[test]
    fn records_should_share_attempt_but_not_dispatch_sequence_when_retrying() {
        let telemetry = AttemptTelemetry::new("trace", "chain", "combo");
        let provider = ProviderId::new("p");
        let first = telemetry.start(
            1,
            0,
            ChainTargetRole::Target,
            DispatchKind::Target,
            &provider,
            "m",
        );
        let retry = telemetry.start(
            1,
            0,
            ChainTargetRole::Target,
            DispatchKind::CredentialRetry,
            &provider,
            "m",
        );
        first.superseded();
        retry.finish(DispatchOutcome::Succeeded, 200, Some("success"));
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.dispatches[0].outcome, DispatchOutcome::Superseded);
        assert_eq!(snapshot.dispatches[1].dispatch_seq, 2);
        assert_eq!(
            snapshot.dispatches[0].chain_attempt,
            snapshot.dispatches[1].chain_attempt
        );
        assert_eq!(snapshot.chain.serving_dispatch_seq, Some(2));
    }

    #[test]
    fn cancelled_chain_should_mark_a_response_received_dispatch_dropped() {
        let telemetry = AttemptTelemetry::new("trace", "chain", "combo");
        let ticket = telemetry.start(
            1,
            0,
            ChainTargetRole::Target,
            DispatchKind::Target,
            &ProviderId::new("p"),
            "m",
        );
        ticket.response(200);
        telemetry.cancelled();
        let snapshot = telemetry.snapshot();
        assert_eq!(snapshot.chain.outcome, Some(crate::ChainOutcome::Aborted));
        assert_eq!(snapshot.dispatches[0].outcome, DispatchOutcome::Aborted);
        assert!(snapshot.dispatches[0].response_us.is_some());
        assert!(snapshot.dispatches[0].dropped_us.is_some());
    }

    #[test]
    fn dropped_hedge_should_be_abandoned_when_its_sibling_wins() {
        let telemetry = AttemptTelemetry::new("trace", "chain", "combo");
        let ticket = telemetry.start(
            1,
            0,
            ChainTargetRole::Target,
            DispatchKind::Hedge,
            &ProviderId::new("p"),
            "m",
        );
        ticket.hedge_abandoned();
        assert_eq!(
            telemetry.snapshot().dispatches[0].outcome,
            DispatchOutcome::HedgeAbandoned
        );
    }
}
