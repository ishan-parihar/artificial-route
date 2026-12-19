use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ar_route::{
    AttemptOutcome, AttemptResilience, AttemptTelemetry, CanonicalRequest, ChainOutcome,
    ChainTarget, DispatchKind, DispatchOutcome, DispatchRecord, ExecError, Executor, ProviderId,
    Resilience, RouteError, TelemetrySnapshot, Upstream, attempt_loop_observed,
    dispatch_direct_observed,
};
use bytes::Bytes;
use http::StatusCode;

const OK_BODY: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;

#[derive(Clone, Copy, Debug)]
enum Reply {
    Success,
    Failure(u16, Option<Duration>),
    Transport,
    Pending,
}

struct MockExecutor {
    replies: Vec<Reply>,
    calls: AtomicUsize,
    credential_provider: Option<&'static str>,
    credentials: AtomicUsize,
}

impl MockExecutor {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            calls: AtomicUsize::new(0),
            credential_provider: None,
            credentials: AtomicUsize::new(0),
        }
    }

    fn pooled(
        provider: &'static str,
        credentials: usize,
        replies: impl IntoIterator<Item = Reply>,
    ) -> Self {
        Self {
            replies: replies.into_iter().collect(),
            calls: AtomicUsize::new(0),
            credential_provider: Some(provider),
            credentials: AtomicUsize::new(credentials),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Executor for MockExecutor {
    fn call<'a>(
        &'a self,
        provider: &'a ProviderId,
        _canonical: &'a CanonicalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = self.replies.get(call).copied().unwrap_or(Reply::Success);
        if self.credential_provider == Some(provider.as_str()) {
            let _ =
                self.credentials
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                        Some(remaining.saturating_sub(1))
                    });
        }
        Box::pin(async move {
            match reply {
                Reply::Success => Ok(Upstream::success(Box::pin(futures::stream::once(async {
                    Bytes::from_static(OK_BODY.as_bytes())
                })))),
                Reply::Failure(status, retry_after) => Ok(Upstream::failure(
                    StatusCode::from_u16(status).expect("valid test status"),
                    Bytes::from_static(b"upstream failure"),
                    retry_after,
                )),
                Reply::Transport => Err(ExecError::Transport("test transport".to_owned())),
                Reply::Pending => futures::future::pending().await,
            }
        })
    }

    fn usable_credentials(&self, provider: &ProviderId) -> usize {
        if self.credential_provider == Some(provider.as_str()) {
            self.credentials.load(Ordering::SeqCst)
        } else {
            0
        }
    }
}

fn request() -> CanonicalRequest {
    CanonicalRequest::new("combo", Bytes::from_static(b"{}"))
}

fn target(provider: &str, model: &str) -> ChainTarget {
    ChainTarget::new(ProviderId::new(provider), Arc::<str>::from(model))
}

fn telemetry(name: &str) -> AttemptTelemetry {
    AttemptTelemetry::new("trace-test", name, "combo")
}

async fn run(
    exec: &MockExecutor,
    chain: &[ChainTarget],
    cfg: AttemptResilience,
    telemetry: AttemptTelemetry,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_observed(
        &request(),
        chain,
        exec,
        &Resilience::new(),
        None,
        0,
        Some(cfg),
        Some(telemetry),
    )
    .await
}

fn dispatch(snapshot: &TelemetrySnapshot, seq: u64) -> &DispatchRecord {
    snapshot
        .dispatches
        .iter()
        .find(|record| record.dispatch_seq == seq)
        .unwrap_or_else(|| panic!("missing dispatch {seq}: {:?}", snapshot.dispatches))
}

fn assert_no_pending(snapshot: &TelemetrySnapshot) {
    assert!(
        snapshot
            .dispatches
            .iter()
            .all(|record| record.outcome != DispatchOutcome::Pending),
        "pending dispatches remained: {:?}",
        snapshot.dispatches
    );
}

fn assert_serving_correlation(snapshot: &TelemetrySnapshot) -> &DispatchRecord {
    let seq = snapshot
        .chain
        .serving_dispatch_seq
        .expect("a successful chain must name its serving dispatch");
    let serving = dispatch(snapshot, seq);
    assert_eq!(serving.outcome, DispatchOutcome::Succeeded);
    assert_eq!(
        snapshot.chain.serving_target_index,
        Some(serving.target_index)
    );
    assert_eq!(snapshot.chain.provider.as_ref(), Some(&serving.provider));
    assert_eq!(
        snapshot.chain.model.as_deref(),
        Some(serving.model.as_ref() as &str)
    );
    serving
}

#[tokio::test]
async fn ordinary_success_has_one_dispatch_and_one_terminal_chain() {
    let exec = MockExecutor::new([Reply::Success]);
    let observed = telemetry("ordinary-success");
    let outcome = run(
        &exec,
        &[target("p1", "m1")],
        AttemptResilience::legacy(),
        observed.clone(),
    )
    .await
    .expect("ordinary success");

    assert!(matches!(outcome, AttemptOutcome::Succeeded { .. }));
    assert_eq!(exec.calls(), 1);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Succeeded));
    assert!(snapshot.chain.ended_us.is_some());
    assert_eq!(snapshot.chain.attempts, 1);
    assert_eq!(snapshot.chain.dispatches, 1);
    assert_eq!(snapshot.dispatches.len(), 1);
    let only = dispatch(&snapshot, 1);
    assert_eq!(only.chain_attempt, 1);
    assert_eq!(only.target_index, 0);
    assert_eq!(only.kind, DispatchKind::Target);
    assert_eq!(only.outcome, DispatchOutcome::Succeeded);
    assert_eq!(only.status, Some(200));
    assert_serving_correlation(&snapshot);
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn failover_counts_actual_dispatches_and_correlates_the_serving_target() {
    let exec = MockExecutor::new([Reply::Failure(503, None), Reply::Success]);
    let observed = telemetry("failover");
    let outcome = run(
        &exec,
        &[target("p1", "m1"), target("p2", "m2")],
        AttemptResilience::legacy(),
        observed.clone(),
    )
    .await
    .expect("failover should succeed");

    assert!(matches!(
        &outcome,
        AttemptOutcome::Succeeded { provider, attempts: 2, .. } if provider.as_str() == "p2"
    ));
    assert_eq!(exec.calls(), 2);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Succeeded));
    assert_eq!(snapshot.chain.attempts, 2);
    assert_eq!(snapshot.chain.dispatches, 2);
    assert_eq!(snapshot.dispatches.len(), 2);

    let failed = dispatch(&snapshot, 1);
    assert_eq!(failed.kind, DispatchKind::Target);
    assert_eq!(failed.outcome, DispatchOutcome::Failed);
    assert_eq!(failed.status, Some(503));
    assert_eq!(failed.chain_attempt, 1);
    assert_eq!(failed.target_index, 0);

    let serving = assert_serving_correlation(&snapshot);
    assert_eq!(serving.dispatch_seq, 2);
    assert_eq!(serving.chain_attempt, 2);
    assert_eq!(serving.target_index, 1);
    assert_eq!(serving.provider.as_str(), "p2");
    assert_eq!(serving.model.as_ref() as &str, "m2");
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn intra_retry_shares_chain_attempt_but_has_distinct_factual_dispatches() {
    let exec = MockExecutor::new([Reply::Failure(429, Some(Duration::ZERO)), Reply::Success]);
    let cfg = AttemptResilience {
        intra_retry: true,
        intra_retry_max_hint: Duration::ZERO,
        ..AttemptResilience::legacy()
    };
    let observed = telemetry("intra-retry");
    let outcome = run(&exec, &[target("p1", "m1")], cfg, observed.clone())
        .await
        .expect("intra retry should succeed");

    assert!(matches!(
        outcome,
        AttemptOutcome::Succeeded { attempts: 1, .. }
    ));
    assert_eq!(exec.calls(), 2);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.attempts, 1);
    assert_eq!(snapshot.chain.dispatches, 2);
    let first = dispatch(&snapshot, 1);
    let retry = dispatch(&snapshot, 2);
    assert_eq!(first.chain_attempt, retry.chain_attempt);
    assert_eq!(first.chain_attempt, 1);
    assert_ne!(first.dispatch_seq, retry.dispatch_seq);
    assert_eq!(first.kind, DispatchKind::Target);
    assert_eq!(retry.kind, DispatchKind::IntraRetry);
    assert_eq!(first.outcome, DispatchOutcome::Superseded);
    assert_eq!(first.status, Some(429));
    assert_eq!(retry.outcome, DispatchOutcome::Succeeded);
    assert_eq!(retry.status, Some(200));
    assert_eq!(assert_serving_correlation(&snapshot).dispatch_seq, 2);
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn credential_retry_shares_chain_attempt_but_has_distinct_factual_dispatches() {
    let exec = MockExecutor::pooled("pool", 2, [Reply::Failure(503, None), Reply::Success]);
    let observed = telemetry("credential-retry");
    let outcome = run(
        &exec,
        &[target("pool", "m1")],
        AttemptResilience::legacy(),
        observed.clone(),
    )
    .await
    .expect("credential retry should succeed");

    assert!(matches!(
        outcome,
        AttemptOutcome::Succeeded { attempts: 1, .. }
    ));
    assert_eq!(exec.calls(), 2);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.attempts, 1);
    assert_eq!(snapshot.chain.dispatches, 2);
    let first = dispatch(&snapshot, 1);
    let retry = dispatch(&snapshot, 2);
    assert_eq!(first.chain_attempt, retry.chain_attempt);
    assert_eq!(first.chain_attempt, 1);
    assert_ne!(first.dispatch_seq, retry.dispatch_seq);
    assert_eq!(first.kind, DispatchKind::Target);
    assert_eq!(retry.kind, DispatchKind::CredentialRetry);
    assert_eq!(first.outcome, DispatchOutcome::Failed);
    assert_eq!(first.status, Some(503));
    assert_eq!(retry.outcome, DispatchOutcome::Succeeded);
    assert_eq!(retry.status, Some(200));
    assert_eq!(assert_serving_correlation(&snapshot).dispatch_seq, 2);
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn hedge_loser_is_abandoned_and_serving_correlation_names_the_hedge_target() {
    let exec = MockExecutor::new([Reply::Pending, Reply::Success]);
    let cfg = AttemptResilience {
        hedge_delay: Duration::from_millis(10),
        hedge_max_body: 1024,
        ..AttemptResilience::legacy()
    };
    let observed = telemetry("hedge");
    let outcome = run(
        &exec,
        &[target("p1", "m1"), target("p2", "m2")],
        cfg,
        observed.clone(),
    )
    .await
    .expect("the hedge should win");

    // Phase 0 deliberately leaves the legacy AttemptOutcome provider/model
    // attribution unchanged. The dispatch snapshot below records which upstream
    // actually supplied the accepted response; correcting the older outcome
    // attribution is a separate routing-behavior change.
    assert!(matches!(&outcome, AttemptOutcome::Succeeded { .. }));
    assert_eq!(exec.calls(), 2);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Succeeded));
    assert_eq!(snapshot.chain.attempts, 1);
    assert_eq!(snapshot.chain.dispatches, 2);

    let loser = dispatch(&snapshot, 1);
    assert_eq!(loser.kind, DispatchKind::Target);
    assert_eq!(loser.provider.as_str(), "p1");
    assert_eq!(loser.outcome, DispatchOutcome::HedgeAbandoned);

    let winner = dispatch(&snapshot, 2);
    assert_eq!(winner.kind, DispatchKind::Hedge);
    assert_eq!(winner.provider.as_str(), "p2");
    assert_eq!(winner.model.as_ref() as &str, "m2");
    assert_eq!(winner.target_index, 1);
    assert_eq!(winner.outcome, DispatchOutcome::Succeeded);
    assert_eq!(
        snapshot.chain.serving_dispatch_seq,
        Some(winner.dispatch_seq)
    );
    assert_eq!(
        snapshot.chain.serving_target_index,
        Some(winner.target_index)
    );
    assert_serving_correlation(&snapshot);
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn cancelling_an_in_flight_attempt_leaves_no_pending_dispatch() {
    let exec = Arc::new(MockExecutor::new([Reply::Pending]));
    let observed = telemetry("cancellation");
    let task = {
        let exec = Arc::clone(&exec);
        let observed = observed.clone();
        tokio::spawn(async move {
            attempt_loop_observed(
                &request(),
                &[target("p1", "m1")],
                exec.as_ref(),
                &Resilience::new(),
                None,
                0,
                Some(AttemptResilience::legacy()),
                Some(observed),
            )
            .await
        })
    };

    for _ in 0..100 {
        if exec.calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(exec.calls(), 1, "the attempt never started");
    task.abort();
    assert!(task.await.expect_err("cancelled task").is_cancelled());

    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Aborted));
    assert!(snapshot.chain.ended_us.is_some());
    assert_eq!(snapshot.dispatches.len(), 1);
    assert_eq!(
        snapshot.dispatches[0].outcome,
        DispatchOutcome::Aborted,
        "cancellation must terminally mark the in-flight dispatch"
    );
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn direct_dispatch_records_success_without_an_attempt_loop() {
    let exec = MockExecutor::new([Reply::Success]);
    let observed = telemetry("direct-success");
    let result =
        dispatch_direct_observed(&exec, &ProviderId::new("p1"), &request(), observed.clone())
            .await
            .expect("direct success");
    assert!(result.status.is_success());
    assert_eq!(exec.calls(), 1);
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Succeeded));
    assert_eq!(snapshot.chain.attempts, 1);
    assert_eq!(snapshot.chain.dispatches, 1);
    assert_serving_correlation(&snapshot);
    assert_no_pending(&snapshot);
}

#[tokio::test]
async fn direct_dispatch_records_http_and_executor_failures() {
    for (reply, expected_outcome, expected_rule) in [
        (
            Reply::Failure(503, None),
            DispatchOutcome::Failed,
            "http_error",
        ),
        (
            Reply::Transport,
            DispatchOutcome::TransportError,
            "transport_error",
        ),
    ] {
        let exec = MockExecutor::new([reply]);
        let observed = telemetry("direct-failure");
        let _ =
            dispatch_direct_observed(&exec, &ProviderId::new("p1"), &request(), observed.clone())
                .await;
        assert_eq!(exec.calls(), 1, "a direct call never retries");
        let snapshot = observed.snapshot();
        assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Failover));
        assert_eq!(snapshot.dispatches.len(), 1);
        assert_eq!(snapshot.dispatches[0].outcome, expected_outcome);
        assert_eq!(snapshot.dispatches[0].classifier_rule, Some(expected_rule));
        assert_no_pending(&snapshot);
    }
}

#[tokio::test]
async fn cancelling_a_direct_dispatch_leaves_no_pending_chain_or_dispatch() {
    let exec = Arc::new(MockExecutor::new([Reply::Pending]));
    let observed = telemetry("direct-cancellation");
    let task = {
        let exec = Arc::clone(&exec);
        let observed = observed.clone();
        tokio::spawn(async move {
            dispatch_direct_observed(exec.as_ref(), &ProviderId::new("p1"), &request(), observed)
                .await
        })
    };
    for _ in 0..100 {
        if exec.calls() == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(exec.calls(), 1);
    task.abort();
    assert!(task.await.expect_err("cancelled task").is_cancelled());
    let snapshot = observed.snapshot();
    assert_eq!(snapshot.chain.outcome, Some(ChainOutcome::Aborted));
    assert_eq!(snapshot.dispatches.len(), 1);
    assert_eq!(snapshot.dispatches[0].outcome, DispatchOutcome::Aborted);
    assert_no_pending(&snapshot);
}
