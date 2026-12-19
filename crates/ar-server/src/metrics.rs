//! Prometheus text exposition, hand-rolled.
//!
//! `docs/03-crates-and-deps.md` lists the `prometheus` client crate, and neither
//! the HTTP layer nor the routing layer needs it: the counters are integer adds
//! behind atomics or a capped mutex, and a fixed exposition needs only `write!`.
//! A client would add a registry, a label-validation layer and a protobuf
//! dependency against the "minimal-RAM" budget in `docs/00-overview.md`.
//!
//! Cardinality is bounded by construction. HTTP status classes, terminal request
//! outcomes, and dispatch outcomes are enums. A dispatch provider is an
//! [`ar_route::ProviderId`], meaning a registry identifier rather than a model,
//! trace, status, classifier, or error string. At most
//! [`MAX_DISPATCH_SERIES`] provider/outcome samples are retained; further
//! providers collapse into the reserved `provider="other"` overflow series while
//! retaining their bounded outcome label.
//!
//! # Two layers, one endpoint
//!
//! [`Metrics`] counts *transport and routing reliability*: HTTP outcomes,
//! terminal chain outcomes, chain attempts, actual router dispatches, and
//! catalog refreshes. [`ar_obs::Metrics`] counts *work*: tokens, cost, cache
//! disposition, queue lane, and duration histograms, labelled by
//! `provider|family|decision`. Both render to the same exposition format and
//! `/metrics` prints them together.
//!
//! They are separate because they answer separate questions and neither can
//! substitute for the other: "is the proxy returning 503s" is not derivable from
//! token counts, and "what did this request cost" is not derivable from an
//! outcome class. One registry for both would mean either dropping the histograms
//! or dropping the outcome taxonomy, and `docs/04` asks for both.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use ar_obs::metrics::ServedTarget;
use ar_route::{
    ChainOutcome, DispatchOutcome as RouterDispatchOutcome, ProviderId, TelemetrySnapshot,
};

/// Hard ceiling on distinct router-dispatch provider/outcome series.
///
/// The implementation reserves one provider slot for overflow. With three
/// outcome labels this retains at most 510 samples, below the declared 512 cap.
pub const MAX_DISPATCH_SERIES: usize = 512;

const DISPATCH_OUTCOME_COUNT: usize = 3;
const MAX_DISPATCH_PROVIDERS: usize = MAX_DISPATCH_SERIES / DISPATCH_OUTCOME_COUNT;
const OTHER_PROVIDER: &str = "other";

/// Response status label. Bucketed to the class, not the exact code, so a
/// provider that varies its 5xx cannot inflate the series count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// 2xx.
    Ok,
    /// 4xx other than 429.
    Client,
    /// 429 or 503.
    Throttled,
    /// 5xx other than 503.
    Upstream,
    /// No usable HTTP status (transport failure, timeout).
    Transport,
}

impl Outcome {
    /// Label as it appears in the exposition text.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Client => "client",
            Self::Throttled => "throttled",
            Self::Upstream => "upstream",
            Self::Transport => "transport",
        }
    }
}

/// Terminal outcome of one original request's routing chain.
///
/// This is deliberately distinct from [`Outcome`], which classifies the HTTP
/// response in middleware. One original request contributes exactly one of these
/// outcomes when [`Metrics::observe_terminal_request`] or
/// [`Metrics::observe_snapshot`] is called at chain termination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RequestOutcome {
    /// The first chain target served the request.
    PrimarySuccess = 0,
    /// A later chain target served the request.
    FallbackSuccess = 1,
    /// The chain exhausted with non-rate-limit failures.
    ExhaustedFailure = 2,
    /// The chain ended throttled or with a spent allowance.
    Throttled = 3,
    /// Routing stopped without an accepted response, including timeout/abort.
    Aborted = 4,
}

impl RequestOutcome {
    /// Every terminal outcome, in stable exposition order.
    pub const ALL: [Self; 5] = [
        Self::PrimarySuccess,
        Self::FallbackSuccess,
        Self::ExhaustedFailure,
        Self::Throttled,
        Self::Aborted,
    ];

    /// Bounded label as it appears in the exposition text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimarySuccess => "primary_success",
            Self::FallbackSuccess => "fallback_success",
            Self::ExhaustedFailure => "exhausted_failure",
            Self::Throttled => "throttled",
            Self::Aborted => "aborted",
        }
    }
}

/// Terminal outcome of one actual router dispatch to a provider.
///
/// Same-target credential retries and intra-retries are separate dispatches but
/// do not increase the legacy chain-attempt count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DispatchOutcome {
    /// The router accepted this call's response.
    Success = 0,
    /// The router rejected this call, including a transport failure.
    Failure = 1,
    /// The call ended without an accepted provider verdict.
    Aborted = 2,
}

impl DispatchOutcome {
    /// Every dispatch outcome, in stable exposition order.
    pub const ALL: [Self; DISPATCH_OUTCOME_COUNT] = [Self::Success, Self::Failure, Self::Aborted];

    /// Bounded label as it appears in the exposition text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Aborted => "aborted",
        }
    }

    fn from_router(outcome: RouterDispatchOutcome) -> Self {
        match outcome {
            RouterDispatchOutcome::Succeeded => Self::Success,
            RouterDispatchOutcome::Failed
            | RouterDispatchOutcome::TransportError
            | RouterDispatchOutcome::Superseded => Self::Failure,
            RouterDispatchOutcome::Pending
            | RouterDispatchOutcome::Aborted
            | RouterDispatchOutcome::ClientAborted
            | RouterDispatchOutcome::HedgeAbandoned => Self::Aborted,
        }
    }
}

/// Recovers a poisoned lock instead of propagating it.
///
/// A panic during observation must not make every later metrics scrape fail.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counter set. Fixed enums and a capped provider map bound the exposition shape.
#[derive(Debug, Default)]
pub struct Metrics {
    /// The routing/work half, rendered by `ar-obs`.
    ///
    /// This owns the histograms and token/cost series printed beside these
    /// transport and reliability counters.
    pub work: ar_obs::Metrics,
    requests: AtomicU64,
    throttled: AtomicU64,
    failed_over: AtomicU64,
    successful_fallbacks: AtomicU64,
    attempts: AtomicU64,
    request_outcomes: [AtomicU64; RequestOutcome::ALL.len()],
    dispatches: Mutex<BTreeMap<Box<str>, [u64; DISPATCH_OUTCOME_COUNT]>>,
    models_refresh: AtomicU64,
}

impl Metrics {
    /// Builds a zeroed counter set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts one HTTP response by its bounded status class.
    ///
    /// This legacy middleware observation is independent of terminal chain
    /// outcomes. In particular, it owns `ar_http_throttled_total`; do not also
    /// increment that counter from [`Metrics::observe_terminal_request`].
    pub fn observe_request(&self, outcome: Outcome) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        if outcome == Outcome::Throttled {
            self.throttled.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counts one original request by its terminal routing-chain outcome.
    ///
    /// `FallbackSuccess` increments `ar_route_successful_fallbacks_total`.
    /// `ExhaustedFailure` alone increments the legacy
    /// `ar_route_failovers_total`; throttled and aborted chains do not.
    /// Call exactly once per original request at chain termination.
    pub fn observe_terminal_request(&self, outcome: RequestOutcome) {
        self.request_outcomes[outcome as usize].fetch_add(1, Ordering::Relaxed);
        match outcome {
            RequestOutcome::FallbackSuccess => {
                self.successful_fallbacks.fetch_add(1, Ordering::Relaxed);
            }
            RequestOutcome::ExhaustedFailure => {
                self.failed_over.fetch_add(1, Ordering::Relaxed);
            }
            RequestOutcome::PrimarySuccess
            | RequestOutcome::Throttled
            | RequestOutcome::Aborted => {}
        }
    }

    /// Counts one exhausted non-rate-limit chain for legacy compatibility.
    ///
    /// New integrations should normally call [`Metrics::observe_snapshot`]
    /// instead, which preserves this meaning automatically. Do not call both for
    /// the same chain. Successful fallback never calls this method.
    pub fn observe_failover(&self) {
        self.failed_over.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts `n` legacy chain attempts, excluding same-target retries.
    ///
    /// This retains the established `ar_upstream_attempts_total` meaning. Actual
    /// `Executor::call` invocations, including credential retries and hedges, are
    /// counted separately by [`Metrics::observe_router_dispatch`].
    pub fn observe_attempts(&self, n: u64) {
        self.attempts.fetch_add(n, Ordering::Relaxed);
    }

    /// Counts one actual router dispatch by registry provider and target outcome.
    ///
    /// The provider map is capped. Once full, new provider identifiers collapse
    /// into `provider="other"`; the three outcome labels remain distinct. No
    /// model, trace, status, classifier, or error value is accepted here.
    pub fn observe_router_dispatch(&self, provider: &ProviderId, outcome: DispatchOutcome) {
        let mut providers = lock(&self.dispatches);
        if let Some(counts) = providers.get_mut(provider.as_str()) {
            counts[outcome as usize] = counts[outcome as usize].saturating_add(1);
            return;
        }
        // Reserve the final provider slot for overflow so inserting `other` can
        // never push the map, and therefore the exposition, past its bound.
        let provider = if providers.len() < MAX_DISPATCH_PROVIDERS - 1 {
            provider.as_str()
        } else {
            OTHER_PROVIDER
        };
        let counts = providers
            .entry(Box::from(provider))
            .or_insert([0; DISPATCH_OUTCOME_COUNT]);
        counts[outcome as usize] = counts[outcome as usize].saturating_add(1);
    }

    /// Derives `Primary` versus `Failover` from the explicit serving dispatch.
    ///
    /// Returns `None` unless the chain succeeded and its serving sequence names a
    /// dispatch that also succeeded. This fails closed instead of hardcoding a
    /// successful response as `Primary` when telemetry is incomplete.
    #[must_use]
    pub fn decision_for_snapshot(snapshot: &TelemetrySnapshot) -> Option<ar_obs::Decision> {
        if snapshot.chain.outcome != Some(ChainOutcome::Succeeded) {
            return None;
        }
        let serving_seq = snapshot.chain.serving_dispatch_seq?;
        let serving_index = snapshot.chain.serving_target_index?;
        let serving = snapshot
            .dispatches
            .iter()
            .find(|dispatch| dispatch.dispatch_seq == serving_seq)?;
        if serving.outcome != RouterDispatchOutcome::Succeeded
            || serving.target_index != serving_index
        {
            return None;
        }
        Some(ar_obs::Decision::for_served_target(
            ServedTarget::from_index(serving_index),
        ))
    }

    /// Records one terminal telemetry snapshot and returns its served decision.
    ///
    /// This updates terminal request outcomes and every actual dispatch,
    /// legacy chain attempts, successful fallbacks, and exhausted-chain legacy
    /// failovers. Call exactly once when the chain terminates, and use this in
    /// place of separate [`Metrics::observe_attempts`] and
    /// [`Metrics::observe_failover`] calls for that chain. HTTP observations in
    /// middleware remain separate.
    ///
    /// A successful chain with no valid serving dispatch returns `None` and does
    /// not invent a terminal success classification. Its completed dispatches and
    /// legacy chain-attempt count are still recorded.
    pub fn observe_snapshot(&self, snapshot: &TelemetrySnapshot) -> Option<ar_obs::Decision> {
        let outcome = snapshot.chain.outcome?;
        let decision = Self::decision_for_snapshot(snapshot);
        for dispatch in &snapshot.dispatches {
            let outcome = DispatchOutcome::from_router(dispatch.outcome);
            self.observe_router_dispatch(&dispatch.provider, outcome);
        }

        self.observe_attempts(u64::from(snapshot.chain.attempts));
        let terminal = match outcome {
            ChainOutcome::Succeeded => match decision {
                Some(ar_obs::Decision::Primary) => RequestOutcome::PrimarySuccess,
                Some(ar_obs::Decision::Failover) => RequestOutcome::FallbackSuccess,
                _ => return decision,
            },
            ChainOutcome::Retry => RequestOutcome::Throttled,
            ChainOutcome::Failover => RequestOutcome::ExhaustedFailure,
            ChainOutcome::Aborted => RequestOutcome::Aborted,
        };
        self.observe_terminal_request(terminal);
        decision
    }

    /// Number of non-zero router-dispatch provider/outcome series currently held.
    #[must_use]
    pub fn dispatch_series_len(&self) -> usize {
        lock(&self.dispatches)
            .values()
            .map(|counts| counts.iter().filter(|count| **count > 0).count())
            .sum()
    }

    /// Counts one `/v1/models` revalidation pass.
    pub fn observe_models_refresh(&self) {
        self.models_refresh.fetch_add(1, Ordering::Relaxed);
    }

    /// Renders the Prometheus text exposition format (`text/plain; version=0.0.4`).
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(1024);
        let counters = [
            (
                "ar_http_requests_total",
                "HTTP responses served, by the middleware observation.",
                self.requests.load(Ordering::Relaxed),
            ),
            (
                "ar_http_throttled_total",
                "HTTP responses answered 429/503.",
                self.throttled.load(Ordering::Relaxed),
            ),
            (
                "ar_route_failovers_total",
                "Original requests whose whole chain exhausted with non-rate-limit failures; successful fallbacks and throttled chains are excluded.",
                self.failed_over.load(Ordering::Relaxed),
            ),
            (
                "ar_route_successful_fallbacks_total",
                "Original requests served successfully by a later chain target.",
                self.successful_fallbacks.load(Ordering::Relaxed),
            ),
            (
                "ar_upstream_attempts_total",
                "Legacy chain attempts dispatched, excluding same-target retries; actual router calls live in ar_router_dispatches_total.",
                self.attempts.load(Ordering::Relaxed),
            ),
            (
                "ar_models_refresh_total",
                "/v1/models revalidations.",
                self.models_refresh.load(Ordering::Relaxed),
            ),
        ];
        for (name, help, value) in counters {
            render_counter(&mut out, name, help, value);
        }

        let _ = writeln!(
            out,
            "# HELP ar_request_outcomes_total Original requests by terminal routing-chain outcome."
        );
        let _ = writeln!(out, "# TYPE ar_request_outcomes_total counter");
        for outcome in RequestOutcome::ALL {
            let _ = writeln!(
                out,
                "ar_request_outcomes_total{{outcome=\"{}\"}} {}",
                outcome.as_str(),
                self.request_outcomes[outcome as usize].load(Ordering::Relaxed)
            );
        }

        let _ = writeln!(
            out,
            "# HELP ar_router_dispatches_total Actual router dispatch calls by bounded registry provider and target outcome."
        );
        let _ = writeln!(out, "# TYPE ar_router_dispatches_total counter");
        for (provider, counts) in lock(&self.dispatches).iter() {
            for (outcome, count) in DispatchOutcome::ALL.iter().zip(counts) {
                if *count == 0 {
                    continue;
                }
                let _ = write!(out, "ar_router_dispatches_total{{provider=\"");
                write_label_value(&mut out, provider);
                let _ = writeln!(out, "\",outcome=\"{}\"}} {count}", outcome.as_str());
            }
        }

        // The routing/work half remains a separate appended document.
        out.push_str(&self.work.render());
        out
    }
}

fn render_counter(out: &mut String, name: &str, help: &str, value: u64) {
    // `write!` to a String cannot fail; ignoring the Result avoids unwrap.
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} counter");
    let _ = writeln!(out, "{name} {value}");
}

fn write_label_value(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '\\' => {
                let _ = out.write_str("\\\\");
            }
            '"' => {
                let _ = out.write_str("\\\"");
            }
            '\n' => {
                let _ = out.write_str("\\n");
            }
            _ => {
                let _ = out.write_char(ch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ar_obs::Decision;
    use ar_route::{
        ChainOutcome, ChainRecord, ChainTargetRole, DispatchKind,
        DispatchOutcome as RouterDispatchOutcome, DispatchRecord, ProviderId, Strng,
        TelemetrySnapshot,
    };

    use super::{DispatchOutcome, MAX_DISPATCH_SERIES, Metrics, Outcome, RequestOutcome};

    fn dispatch(seq: u64, target_index: usize, outcome: RouterDispatchOutcome) -> DispatchRecord {
        DispatchRecord {
            trace_id: Strng::from("trace-test"),
            chain_id: Strng::from("chain-test"),
            dispatch_seq: seq,
            chain_attempt: 1,
            target_index,
            role: ChainTargetRole::Target,
            kind: DispatchKind::Target,
            provider: ProviderId::new("openai"),
            model: Strng::from("model-must-not-be-a-label"),
            started_us: 0,
            headers_us: None,
            response_us: None,
            first_byte_us: None,
            completed_us: None,
            dropped_us: None,
            outcome,
            status: Some(500),
            classifier_rule: Some("classifier-must-not-be-a-label"),
        }
    }

    fn snapshot(
        outcome: ChainOutcome,
        attempts: u16,
        serving: Option<u64>,
        dispatches: Vec<DispatchRecord>,
    ) -> TelemetrySnapshot {
        TelemetrySnapshot {
            chain: ChainRecord {
                trace_id: Strng::from("trace-test"),
                chain_id: Strng::from("chain-test"),
                requested_model: Strng::from("requested-model-must-not-be-a-label"),
                wall_started_unix_ms: 0,
                ended_us: Some(1),
                outcome: Some(outcome),
                attempts,
                dispatches: dispatches.len() as u64,
                serving_dispatch_seq: serving,
                serving_target_index: serving.and_then(|seq| {
                    dispatches
                        .iter()
                        .find(|dispatch| dispatch.dispatch_seq == seq)
                        .map(|dispatch| dispatch.target_index)
                }),
                status: Some(500),
                provider: Some(ProviderId::new("openai")),
                model: Some(Strng::from("model-must-not-be-a-label")),
                classifier_rule: Some("classifier-must-not-be-a-label"),
            },
            dispatches,
        }
    }

    #[test]
    fn renders_counter_with_type_and_help() {
        let text = Metrics::new().render();
        assert!(text.contains("# TYPE ar_http_requests_total counter\nar_http_requests_total 0\n"));
    }

    #[test]
    fn counts_served_requests() {
        let m = Metrics::new();
        m.observe_request(Outcome::Ok);
        assert!(m.render().contains("\nar_http_requests_total 1\n"));
    }

    #[test]
    fn buckets_throttled_separately_from_total() {
        let m = Metrics::new();
        m.observe_request(Outcome::Throttled);
        m.observe_request(Outcome::Ok);
        let text = m.render();
        assert!(text.contains("ar_http_throttled_total 1"));
    }

    #[test]
    fn counts_legacy_exhausted_failovers() {
        let m = Metrics::new();
        m.observe_failover();
        m.observe_failover();
        assert!(m.render().contains("ar_route_failovers_total 2"));
    }

    #[test]
    fn sums_upstream_attempts_when_one_request_spends_several() {
        let m = Metrics::new();
        m.observe_attempts(3);
        assert!(m.render().contains("ar_upstream_attempts_total 3"));
    }

    #[test]
    fn accumulates_across_requests() {
        let m = Metrics::new();
        m.observe_attempts(2);
        m.observe_attempts(1);
        assert!(m.render().contains("ar_upstream_attempts_total 3"));
    }

    #[test]
    fn distinguishes_successful_fallback_from_exhausted_chain() {
        let m = Metrics::new();
        let fallback = snapshot(
            ChainOutcome::Succeeded,
            2,
            Some(2),
            vec![
                dispatch(1, 0, RouterDispatchOutcome::Failed),
                dispatch(2, 1, RouterDispatchOutcome::Succeeded),
            ],
        );
        let exhausted = snapshot(ChainOutcome::Failover, 1, None, Vec::new());
        let decision = m.observe_snapshot(&fallback);
        m.observe_snapshot(&exhausted);
        let text = m.render();
        assert!(
            decision == Some(Decision::Failover)
                && text.contains("ar_route_successful_fallbacks_total 1\n")
                && text.contains("ar_route_failovers_total 1\n")
                && text.contains("ar_request_outcomes_total{outcome=\"fallback_success\"} 1\n")
                && text.contains("ar_request_outcomes_total{outcome=\"exhausted_failure\"} 1\n")
        );
    }

    #[test]
    fn separates_request_chain_attempt_and_dispatch_denominators() {
        let m = Metrics::new();
        let snapshot = snapshot(
            ChainOutcome::Succeeded,
            2,
            Some(7),
            vec![
                dispatch(1, 0, RouterDispatchOutcome::Failed),
                dispatch(2, 0, RouterDispatchOutcome::Aborted),
                dispatch(3, 1, RouterDispatchOutcome::TransportError),
                dispatch(4, 1, RouterDispatchOutcome::Superseded),
                dispatch(5, 1, RouterDispatchOutcome::HedgeAbandoned),
                dispatch(6, 1, RouterDispatchOutcome::Pending),
                dispatch(7, 1, RouterDispatchOutcome::Succeeded),
            ],
        );
        m.observe_snapshot(&snapshot);
        let text = m.render();
        assert!(
            text.contains("ar_request_outcomes_total{outcome=\"fallback_success\"} 1\n")
                && text.contains("ar_upstream_attempts_total 2\n")
                && text.contains(
                    "ar_router_dispatches_total{provider=\"openai\",outcome=\"failure\"} 3\n"
                )
                && text.contains(
                    "ar_router_dispatches_total{provider=\"openai\",outcome=\"aborted\"} 3\n"
                )
                && text.contains(
                    "ar_router_dispatches_total{provider=\"openai\",outcome=\"success\"} 1\n"
                )
        );
    }

    #[test]
    fn preserves_legacy_counters_without_counting_throttle_as_exhaustion() {
        let m = Metrics::new();
        m.observe_terminal_request(RequestOutcome::FallbackSuccess);
        m.observe_terminal_request(RequestOutcome::ExhaustedFailure);
        m.observe_terminal_request(RequestOutcome::Throttled);
        m.observe_attempts(3);
        let text = m.render();
        assert!(
            text.contains("ar_route_successful_fallbacks_total 1\n")
                && text.contains("ar_route_failovers_total 1\n")
                && text.contains("ar_upstream_attempts_total 3\n")
                && text.contains("ar_http_throttled_total 0\n")
        );
    }

    #[test]
    fn derives_no_decision_when_serving_dispatch_is_missing() {
        let m = Metrics::new();
        let snapshot = snapshot(ChainOutcome::Succeeded, 1, None, Vec::new());
        assert_eq!(Metrics::decision_for_snapshot(&snapshot), None);
        assert_eq!(m.observe_snapshot(&snapshot), None);
    }

    #[test]
    fn ignores_an_incomplete_snapshot_until_the_chain_terminates() {
        let m = Metrics::new();
        let mut snapshot = snapshot(ChainOutcome::Aborted, 1, None, Vec::new());
        snapshot.chain.outcome = None;
        assert_eq!(m.observe_snapshot(&snapshot), None);
        assert!(m.render().contains("ar_upstream_attempts_total 0\n"));
    }

    #[test]
    fn derives_primary_decision_from_the_serving_target_position() {
        let snapshot = snapshot(
            ChainOutcome::Succeeded,
            1,
            Some(1),
            vec![dispatch(1, 0, RouterDispatchOutcome::Succeeded)],
        );
        assert_eq!(
            Metrics::decision_for_snapshot(&snapshot),
            Some(Decision::Primary)
        );
    }

    #[test]
    fn bounds_dispatch_cardinality_and_labels_when_providers_overflow() {
        let m = Metrics::new();
        for index in 0..(MAX_DISPATCH_SERIES + 20) {
            let provider = ProviderId::new(format!("registry-provider-{index}"));
            for outcome in DispatchOutcome::ALL {
                m.observe_router_dispatch(&provider, outcome);
            }
        }
        let text = m.render();
        let samples: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("ar_router_dispatches_total{"))
            .collect();
        assert!(
            m.dispatch_series_len() == MAX_DISPATCH_SERIES - 2
                && samples.len() == m.dispatch_series_len()
                && samples.iter().all(|line| {
                    line.starts_with("ar_router_dispatches_total{provider=\"")
                        && (line.contains("\",outcome=\"success\"} ")
                            || line.contains("\",outcome=\"failure\"} ")
                            || line.contains("\",outcome=\"aborted\"} "))
                        && !line.contains("model")
                        && !line.contains("trace")
                        && !line.contains("status")
                        && !line.contains("classifier")
                })
                && text
                    .contains("ar_router_dispatches_total{provider=\"other\",outcome=\"success\"}")
        );
    }

    #[test]
    fn keeps_legacy_counters_unlabelled_when_bounded_reliability_labels_are_added() {
        let m = Metrics::new();
        m.observe_terminal_request(RequestOutcome::PrimarySuccess);
        m.observe_router_dispatch(&ProviderId::new("openai"), DispatchOutcome::Success);
        let text = m.render();
        let legacy: Vec<&str> = text
            .lines()
            .filter(|line| {
                line.starts_with("ar_http_")
                    || line.starts_with("ar_route_")
                    || line.starts_with("ar_upstream_")
                    || line.starts_with("ar_models_")
            })
            .filter(|line| !line.starts_with("#"))
            .collect();
        assert!(
            legacy.len() == 6
                && legacy.iter().all(|line| !line.contains('{'))
                && text.contains("ar_request_outcomes_total{outcome=\"primary_success\"} 1\n")
                && text.contains(
                    "ar_router_dispatches_total{provider=\"openai\",outcome=\"success\"} 1\n"
                )
        );
    }

    #[test]
    fn renders_the_routing_halfs_series_alongside_the_transport_counters() {
        let m = Metrics::new();
        m.work.observe(&ar_obs::Request {
            provider: "openai",
            family: ar_obs::Family::Balanced,
            decision: ar_obs::Decision::Primary,
            cache: ar_obs::Cache::Miss,
            queue: ar_obs::Queue::Direct,
            queue_pos: 0,
            attempts: 1,
            tokens_in: 12,
            tokens_out: 40,
            cost_micros: 3,
            duration_us: 830,
            queue_wait_us: 0,
        });
        let out = m.render();
        assert!(
            out.contains("ar_http_requests_total")
                && out.contains(r#"ar_tokens_in_total{provider="openai""#)
                && out.contains("ar_request_duration_us")
        );
    }
}
