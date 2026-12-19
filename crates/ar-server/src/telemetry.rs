//! Server-side conversion and persistence of route telemetry snapshots.
//!
//! Routing owns the facts, this module owns their storage representation, and
//! persistence failures never change the client response.

use std::sync::{Arc, Mutex};

use ar_route::{ChainOutcome, ChainTargetRole, DispatchKind, DispatchOutcome, TelemetrySnapshot};

use crate::AppState;

/// Correlation and work-metric classification derived from one terminal chain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ChainObservation {
    /// Decision for token/cost work metrics.
    pub decision: Option<ar_obs::Decision>,
    /// Accepted dispatch used to correlate the usage row.
    pub serving: Option<ServingDispatch>,
}

/// Owned accepted-dispatch identity suitable for moving into a stream tee.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServingDispatch {
    /// HTTP trace ID.
    pub trace_id: String,
    /// Attempt-chain invocation ID.
    pub chain_id: String,
    /// One-based actual dispatch sequence.
    pub dispatch_seq: u64,
}

impl ServingDispatch {
    /// Borrows the correlation for the ledger's opt-in usage API.
    pub(crate) fn correlation(&self) -> ar_tokens::UsageCorrelation<'_> {
        ar_tokens::UsageCorrelation {
            trace_id: &self.trace_id,
            chain_id: &self.chain_id,
            serving_dispatch_seq: self.dispatch_seq,
        }
    }
}

/// Starts one correlated attempt-chain invocation.
pub(crate) fn start(
    trace_id: &str,
    canonical: &ar_route::CanonicalRequest,
) -> ar_route::AttemptTelemetry {
    ar_route::AttemptTelemetry::new(
        trace_id,
        uuid::Uuid::new_v4().to_string(),
        canonical.model.as_ref(),
    )
}

/// Records one terminal chain exactly once and returns its serving correlation.
///
/// This replaces the chain's legacy attempt/failover metrics calls. HTTP
/// middleware observations remain independent.
pub(crate) fn observe(
    state: &AppState,
    telemetry: &ar_route::AttemptTelemetry,
) -> ChainObservation {
    let snapshot = telemetry.snapshot();
    if snapshot.chain.outcome.is_none() {
        return ChainObservation::default();
    }
    observe_snapshot(state, snapshot)
}

fn observe_snapshot(state: &AppState, snapshot: TelemetrySnapshot) -> ChainObservation {
    let decision = state.metrics.observe_snapshot(&snapshot);
    let mut persisted = false;
    if let Some(ledger) = &state.ledger {
        let converted = snapshot_for_ledger(&snapshot);
        match ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_telemetry(&converted.0, &converted.1)
        {
            Ok(()) => persisted = true,
            Err(error) => {
                tracing::warn!(error = %error, trace_id = %snapshot.chain.trace_id, "router telemetry write failed");
            }
        }
    }
    let serving = snapshot
        .chain
        .serving_dispatch_seq
        .filter(|_| persisted && snapshot.chain.outcome == Some(ChainOutcome::Succeeded))
        .map(|dispatch_seq| ServingDispatch {
            trace_id: snapshot.chain.trace_id.to_string(),
            chain_id: snapshot.chain.chain_id.to_string(),
            dispatch_seq,
        });
    ChainObservation { decision, serving }
}

/// Observes a chain on normal completion or drop, at most once.
///
/// The state and telemetry are owned so this guard can move into a deferred
/// response body. A second call after the first is a no-op.
pub(crate) struct ObserveOnDrop {
    state: AppState,
    telemetry: ar_route::AttemptTelemetry,
    done: Arc<Mutex<bool>>,
}

impl ObserveOnDrop {
    pub(crate) fn new(state: &AppState, telemetry: ar_route::AttemptTelemetry) -> Self {
        Self {
            state: state.clone(),
            telemetry,
            done: Arc::new(Mutex::new(false)),
        }
    }

    /// Records the terminal chain now and disarms drop observation.
    pub(crate) fn observe(&self) -> ChainObservation {
        let mut done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *done {
            return ChainObservation::default();
        }
        *done = true;
        drop(done);
        observe(&self.state, &self.telemetry)
    }
}

impl Drop for ObserveOnDrop {
    fn drop(&mut self) {
        let mut done = self
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *done {
            return;
        }
        *done = true;
        drop(done);
        let _ = observe(&self.state, &self.telemetry);
    }
}

fn snapshot_for_ledger(
    snapshot: &TelemetrySnapshot,
) -> (ar_tokens::ChainRecord, Vec<ar_tokens::DispatchRecord>) {
    let chain = &snapshot.chain;
    (
        ar_tokens::ChainRecord {
            trace_id: chain.trace_id.to_string(),
            chain_id: chain.chain_id.to_string(),
            requested_model: chain.requested_model.to_string(),
            wall_started_unix_ms: chain.wall_started_unix_ms,
            ended_us: chain.ended_us,
            outcome: chain.outcome.map(chain_outcome),
            attempts: chain.attempts,
            dispatches: chain.dispatches,
            serving_dispatch_seq: chain.serving_dispatch_seq,
            serving_target_index: chain.serving_target_index,
            status: chain.status,
            provider: chain.provider.as_ref().map(ToString::to_string),
            model: chain.model.as_ref().map(ToString::to_string),
            classifier_rule: chain.classifier_rule.map(str::to_owned),
        },
        snapshot
            .dispatches
            .iter()
            .map(|dispatch| ar_tokens::DispatchRecord {
                trace_id: dispatch.trace_id.to_string(),
                chain_id: dispatch.chain_id.to_string(),
                dispatch_seq: dispatch.dispatch_seq,
                chain_attempt: dispatch.chain_attempt,
                target_index: dispatch.target_index,
                role: match dispatch.role {
                    ChainTargetRole::Target => ar_tokens::ChainTargetRole::Target,
                    ChainTargetRole::Pool => ar_tokens::ChainTargetRole::Pool,
                },
                kind: match dispatch.kind {
                    DispatchKind::Target => ar_tokens::DispatchKind::Target,
                    DispatchKind::CredentialRetry => ar_tokens::DispatchKind::CredentialRetry,
                    DispatchKind::IntraRetry => ar_tokens::DispatchKind::IntraRetry,
                    DispatchKind::FieldDowngrade => ar_tokens::DispatchKind::FieldDowngrade,
                    DispatchKind::Hedge => ar_tokens::DispatchKind::Hedge,
                },
                provider: dispatch.provider.to_string(),
                model: dispatch.model.to_string(),
                started_us: dispatch.started_us,
                headers_us: dispatch.headers_us,
                response_us: dispatch.response_us,
                first_byte_us: dispatch.first_byte_us,
                completed_us: dispatch.completed_us,
                dropped_us: dispatch.dropped_us,
                outcome: match dispatch.outcome {
                    DispatchOutcome::Pending => ar_tokens::DispatchOutcome::Pending,
                    DispatchOutcome::Succeeded => ar_tokens::DispatchOutcome::Succeeded,
                    DispatchOutcome::Failed => ar_tokens::DispatchOutcome::Failed,
                    DispatchOutcome::Aborted => ar_tokens::DispatchOutcome::Aborted,
                    DispatchOutcome::TransportError => ar_tokens::DispatchOutcome::TransportError,
                    DispatchOutcome::ClientAborted => ar_tokens::DispatchOutcome::ClientAborted,
                    DispatchOutcome::Superseded => ar_tokens::DispatchOutcome::Superseded,
                    DispatchOutcome::HedgeAbandoned => ar_tokens::DispatchOutcome::HedgeAbandoned,
                },
                status: dispatch.status,
                classifier_rule: dispatch.classifier_rule.map(str::to_owned),
            })
            .collect(),
    )
}

fn chain_outcome(outcome: ChainOutcome) -> ar_tokens::ChainOutcome {
    match outcome {
        ChainOutcome::Succeeded => ar_tokens::ChainOutcome::Succeeded,
        ChainOutcome::Retry => ar_tokens::ChainOutcome::Retry,
        ChainOutcome::Failover => ar_tokens::ChainOutcome::Failover,
        ChainOutcome::Aborted => ar_tokens::ChainOutcome::Aborted,
    }
}
