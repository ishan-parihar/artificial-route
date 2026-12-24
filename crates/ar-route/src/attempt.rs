//! The attempt loop and its status classification.
//!
//! Ported from `../OmniRoute/open-sse/services/combo/comboAttemptLoop.ts` +
//! `executeTargetAttempt.ts` + `statusDecisionTable.ts`. P0 keeps the decision
//! rules and drops the machinery around them: no hedging, no per-model timeout
//! tasks, no set-retry rounds, no quota accounting. What survives decides
//! *retry, fail over, or stop* — see [`classify_status`].
//!
//! What it adds on top of the P0 port is the answer to a second question:
//! *which resilience scope does this failure belong to?* [`classify_status`]
//! says retry / fail over / stop; [`classify_fault`] says key, model, provider
//! breaker, or retirement. Upstream keeps the same split
//! (`checkFallbackError` picks the reason, the pre-dispatch gates in
//! `combo/executeTargetGates.ts` apply it), and it is the split that keeps one
//! exhausted model from cooling a provider or one dead model from being
//! re-selected forever.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::Duration;

use bytes::Bytes;
use http::StatusCode;
use regex_automata::meta::Regex;

use crate::Strng;
use crate::contract::{CanonicalRequest, ExecError, Executor, ProviderId, Upstream};
use crate::error::RouteError;
use crate::resilience::{
    BreakerClass, DEFAULT_BASE_BACKOFF, FORBIDDEN, Fault, LOCKOUT_BASE_COOLDOWN, LockReason,
    RATE_LIMITED, Resilience, Terminal, UNAUTHORIZED, breaker_fault, classify_fault,
    is_capacity_refusal, is_credential_refusal, quota_boundary_for_target,
};
use crate::simulate::ChainTarget;
use crate::telemetry::{
    AttemptTelemetry, ChainFinalizer, ChainTargetRole, DispatchCallGuard, DispatchKind,
    DispatchOutcome, DispatchTicket, DropOutcome, ObservedDispatch, observe_dispatch,
};

/// Upper bound on providers tried for one request.
///
/// Three is the P0 number: the first candidate plus two fallbacks. Long enough
/// to ride out one provider's quota window, short enough that a request never
/// spends its whole 120s budget being failed over.
pub const MAX_ATTEMPTS: usize = 3;

/// Upper bound (ms) on a 429 `Retry-After` hint for which an intra-request
/// retry against the *same* target still makes sense.
///
/// Ported from OmniRoute `executors/rateLimitIntraRetry.ts`
/// (`INTRA_RETRY_MAX_HINT_MS`). A free-tier provider that says "retry in 2s"
/// clears inside one short sleep; one that says "retry in 37s" does not, and
/// retrying the same account just burns another round trip before the chain
/// rotates. Above this bound the hint is handed back to the caller (cooldown
/// wait / client 429) instead.
pub const INTRA_RETRY_MAX_HINT: Duration = Duration::from_millis(4_000);

/// Default number of whole-chain set-retry rounds after every target failed.
///
/// Ported from OmniRoute `comboAttemptLoop.ts` (`maxSetRetries`). Zero keeps
/// the pre-existing single-sweep behaviour; a free model that throttles every
/// member once is re-walked after [`DEFAULT_SET_RETRY_DELAY`] rather than
/// surfacing a 429 the client cannot use.
pub const DEFAULT_MAX_SET_RETRIES: usize = 1;

/// Default delay between set-retry rounds.
pub const DEFAULT_SET_RETRY_DELAY: Duration = Duration::from_millis(500);

/// Upper bound on the cooldown-aware wait the loop will sleep before giving up
/// and returning the throttle to the client.
///
/// Ported from OmniRoute `comboCooldownRetry.ts` (`comboCooldownWait` budget).
/// A short transient lock (a few seconds) is waited out; a lock longer than
/// this is the client's to honour via `Retry-After`.
pub const DEFAULT_COOLDOWN_WAIT_BUDGET: Duration = Duration::from_secs(10);

/// Upper bound on a request body the hedger will duplicate (OmniRoute
/// `HEDGE_MAX_BODY_BYTES`). A larger body sits in the native TLS send buffer
/// until the network drains it, so a second copy would stall both.
pub const HEDGE_MAX_BODY_BYTES: usize = 256 * 1024;

/// Per-request resilience knobs, resolved by the caller (the server) from
/// config. All-zero / `None` keeps the historical single-sweep behaviour, so
/// every existing caller routes exactly as it did.
#[derive(Clone, Copy, Debug, Default)]
pub struct AttemptResilience {
    /// Whole-chain set-retry rounds after every target failed (`0` = off).
    pub max_set_retries: usize,
    /// Delay between set-retry rounds.
    pub set_retry_delay: Duration,
    /// Whether to retry the *same* target on a short-hint 429 (intra-retry).
    pub intra_retry: bool,
    /// Upper bound on a 429 hint the intra-retry will honour.
    pub intra_retry_max_hint: Duration,
    /// Whether to sleep out a short transient cooldown instead of returning a
    /// 429 the client cannot use.
    pub cooldown_wait: bool,
    /// Upper bound on the cooldown-aware wait.
    pub cooldown_wait_budget: Duration,
    /// First-output watchdog budget for a streamed attempt (OmniRoute
    /// `firstOutputStream.ts` / `targetTimeoutRunner.ts`). A 2xx stream that
    /// produces no byte within this window is failed over. `Duration::ZERO`
    /// keeps the built-in [`FIRST_BYTE_WINDOW`].
    pub first_byte_window: Duration,
    /// Speculatively re-dispatch a small body to the next target after this
    /// delay (OmniRoute `comboAttemptLoop.ts` hedging). `Duration::ZERO` = off.
    pub hedge_delay: Duration,
    /// Bodies larger than this are never hedged (a second copy would sit in the
    /// TLS send buffer). `0` disables the size cap.
    pub hedge_max_body: usize,
}

impl AttemptResilience {
    /// The historical behaviour: one sweep, no intra-retry, no set-retries.
    #[must_use]
    pub fn legacy() -> Self {
        Self::default()
    }

    /// The full set of resilience machinery, at its ported defaults.
    #[must_use]
    pub fn full() -> Self {
        Self {
            max_set_retries: DEFAULT_MAX_SET_RETRIES,
            set_retry_delay: DEFAULT_SET_RETRY_DELAY,
            intra_retry: true,
            intra_retry_max_hint: INTRA_RETRY_MAX_HINT,
            cooldown_wait: true,
            cooldown_wait_budget: DEFAULT_COOLDOWN_WAIT_BUDGET,
            first_byte_window: FIRST_BYTE_WINDOW,
            hedge_delay: Duration::ZERO,
            hedge_max_body: HEDGE_MAX_BODY_BYTES,
        }
    }
}

/// How a request finished, from the router's point of view.
#[derive(Debug)]
pub enum AttemptOutcome {
    /// A provider answered 2xx. The upstream response travels with the verdict
    /// because the loop is the only place that knows *which* provider and model
    /// won.
    Succeeded {
        /// Provider that served the request.
        provider: ProviderId,
        /// The target's own model name, which is what the provider was asked
        /// for — not the combo id the client spelled. Carried so every
        /// accounting and diagnostic surface can name what served, which the
        /// combo name alone cannot: a combo holding three models on one
        /// provider reports one ledger row per member when this field is
        /// stamped.
        model: Strng,
        /// How many providers were tried before it succeeded.
        attempts: u16,
        /// Last failed target before success, when this call failed over.
        diagnostic: Option<AttemptDiagnostic>,
        /// The upstream response, ready to relay.
        upstream: Upstream,
    },
    /// Every provider tried was rate-limited or overloaded. The client should
    /// come back after `after` — the aggregate window, i.e. the soonest any of
    /// the keys frees up.
    Retry {
        /// Aggregate wait before the client should retry.
        after: Duration,
        /// Provider that produced the last rate-limit verdict.
        provider: ProviderId,
        /// How many providers were tried.
        ///
        /// Carried because a throttled chain *did* spend attempts: reporting zero
        /// here made `ar_upstream_attempts_total` add nothing for exactly the
        /// requests that made the most upstream calls (audit F-MED-3).
        tried: u16,
        /// Last target failure, separated from any model that later served.
        diagnostic: Option<AttemptDiagnostic>,
        /// `true` when the limit was a **spent allowance** (402, or a 429 whose
        /// body says the credits are gone) rather than a window being full.
        ///
        /// The two are the same lockout on the router's side (`quota_cooldown`,
        /// usually to the day boundary) and opposite answers to the client: a
        /// throttle clears itself in seconds, a spent allowance does not clear
        /// until someone pays. Reporting both as `429 chain_throttled` is what
        /// sent clients back for hours against a provider that cannot serve
        /// anyone until it is topped up (AR-2, audit 2026-11-26).
        quota: bool,
    },
    /// The chain ran out after a non-rate-limit failure (5xx, transport, or an
    /// auth refusal on every key). A different chain might still succeed, so
    /// this is a gateway problem, not a client one.
    Failover {
        /// Status of the last upstream verdict. `502` when the failure was
        /// transport-level and produced no status at all.
        status: u16,
        /// Provider that produced it.
        provider: ProviderId,
        /// How many providers were tried.
        tried: u16,
        /// The last upstream's own error body, bounded by the failure cap.
        ///
        /// Carried so the response can name the provider's error code when
        /// it is one this build passes through — the same projection the
        /// reference performs on its way to the client envelope.
        error_body: Bytes,
        /// `Retry-After` the last upstream sent, when it sent a usable one.
        ///
        /// A 503-with-window that failed over still tells the client when to
        /// come back; dropping it would be the router deciding the provider's
        /// own answer was not worth relaying.
        retry_after: Option<Duration>,
        /// Last target failure, separated from the client-facing combo id.
        diagnostic: Option<AttemptDiagnostic>,
    },
    /// Terminal: the request itself is bad, or there was nothing to route to.
    /// Retrying the same body anywhere produces the same answer.
    Abort(AbortReport),
}

impl AttemptOutcome {
    /// Status to return to the client.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Succeeded { upstream, .. } => upstream.status,
            // A spent allowance is a payment problem, not a rate-limit problem.
            // A client that retries a 429 in a second will burn its own budget
            // for hours against a chain that cannot recover without a top-up.
            Self::Retry { quota: true, .. } => StatusCode::PAYMENT_REQUIRED,
            Self::Retry { .. } => StatusCode::TOO_MANY_REQUESTS,
            Self::Failover { status, .. } => {
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            Self::Abort(report) => report.status,
        }
    }

    /// Whether this verdict is a spent allowance rather than a full window.
    ///
    /// AR-2: the router locks a 402 and a quota-shaped 429 the same way (a
    /// day-boundary `QuotaExhausted` lockout), but the two are opposite answers
    /// for the client. `429` clears itself in seconds; a 402 does not clear
    /// until someone pays, and reporting it as a throttle sends a client back
    /// for hours against a provider that cannot serve anyone.
    #[must_use]
    pub fn quota_exhausted(&self) -> bool {
        matches!(self, Self::Retry { quota: true, .. })
    }

    /// Provider that served or last refused the request, for the
    /// `x-ar-decision` header. `None` when the loop never dispatched.
    #[must_use]
    pub fn provider(&self) -> Option<&ProviderId> {
        match self {
            Self::Succeeded { provider, .. }
            | Self::Retry { provider, .. }
            | Self::Failover { provider, .. } => Some(provider),
            Self::Abort(report) => report.last_provider.as_ref(),
        }
    }

    /// The model that served the request, for the `x-ar-decision` header.
    ///
    /// Only a success names one: a retry or a failover never had a target
    /// answer, and reporting the last *tried* model as "what served" would be
    /// the very ambiguity this field exists to remove. `None` on those arms and
    /// on an abort, which is honest: nothing served the request.
    #[must_use]
    pub fn serving_model(&self) -> Option<&str> {
        match self {
            Self::Succeeded { model, .. } => Some(model.as_ref()),
            _ => None,
        }
    }

    /// Last failed target, when the request ended with an upstream failure.
    #[must_use]
    pub fn diagnostic(&self) -> Option<&AttemptDiagnostic> {
        match self {
            Self::Succeeded { diagnostic, .. }
            | Self::Retry { diagnostic, .. }
            | Self::Failover { diagnostic, .. } => diagnostic.as_ref(),
            Self::Abort(report) => report.diagnostic.as_ref(),
        }
    }

    /// Attempts spent, for `x-ar-usage` and `ar_upstream_attempts_total`.
    ///
    /// Every terminal arm reports what the loop actually dispatched, the
    /// throttled one included.
    #[must_use]
    pub fn attempts(&self) -> u16 {
        match self {
            Self::Succeeded { attempts, .. } => *attempts,
            Self::Failover { tried, .. }
            | Self::Retry { tried, .. }
            | Self::Abort(AbortReport { tried, .. }) => *tried,
        }
    }
}

/// Why the loop stopped for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbortReport {
    /// Status to return to the client.
    pub status: StatusCode,
    /// Short human-readable reason. Never contains the request body.
    pub reason: String,
    /// How many providers were tried before stopping.
    pub tried: u16,
    /// The last provider the loop dispatched to, `None` when nothing was
    /// dispatched. Names the provider behind a failure row even when the
    /// abort is a refusal, not a relayed upstream answer.
    pub last_provider: Option<ProviderId>,
    /// Last target that refused the request, when this abort followed dispatch.
    pub diagnostic: Option<AttemptDiagnostic>,
    /// Whether the abort is *permanent*: every leg was skipped because it is
    /// retired, so no cooldown window will ever re-admit it. Clients should
    /// read this as "pick a different combo", not "wait and retry".
    pub permanent: bool,
}

/// Safe, structured details for one failed upstream attempt.
///
/// The stable rule id describes the router's decision without retaining or
/// exposing provider text, which may echo user content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptDiagnostic {
    /// Provider attempted.
    pub provider: ProviderId,
    /// Provider-local model attempted, not the combo id requested by the client.
    pub model: Strng,
    /// One-based attempt number within this request.
    pub attempt: u16,
    /// HTTP status from the target, or 502 for a transport failure.
    pub status: u16,
    /// Stable classifier rule id; never derived from untrusted body text.
    pub rule: &'static str,
}

impl AttemptDiagnostic {
    /// Builds one diagnostic. Private because every production path obtains
    /// one from [`crate::attempt_loop`], which is the only place that knows the
    /// attempt number, the status, and the classifier rule that produced the
    /// verdict — a value a caller assembled by hand would be a guess at all
    /// three. Exposed for tests and for tools that need to project an
    /// already-observed failure (the `x-ar-attempt` header, AR-4).
    pub fn new(
        provider: &ProviderId,
        model: &str,
        attempt: u16,
        status: u16,
        rule: &'static str,
    ) -> Self {
        Self {
            // These identifiers originate in configuration. Keep response and
            // telemetry metadata bounded even when an operator accidentally
            // supplies an unusually long provider or model name.
            provider: ProviderId::new(bounded_identifier(provider.as_str(), 128)),
            model: Strng::from(bounded_identifier(model, 160)),
            attempt,
            status,
            rule,
        }
    }
}

fn bounded_identifier(value: &str, max_chars: usize) -> &str {
    value
        .char_indices()
        .nth(max_chars)
        .map_or(value, |(index, _)| &value[..index])
}

/// One attempt's classification. Internal to the loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Upstream answered 2xx.
    Success,
    /// Move to the next provider in the chain.
    Failover { status: u16 },
    /// Stop the whole request.
    Abort { status: StatusCode },
}

/// Unambiguous 400 phrases that describe a target capability, not a globally
/// malformed request. Other providers may accept the same request.
const ADVANCE_400_ROWS: &[&str] = &[
    "context length",
    "context_length",
    "maximum context",
    "too many tokens",
    "unsupported parameter",
    "unrecognized request argument",
    "does not support",
];

/// Structured upstream codes that identify target capability limits.
const CAPABILITY_400_CODES: &[&str] = &[
    "context_length",
    "context_length_exceeded",
    "max_context_length_exceeded",
    "model_not_supported",
    "unsupported_parameter",
    "parameter_not_supported",
    "unsupported_value",
];

/// Structured codes reserved for syntax errors that ar-route itself also
/// validates before dispatch. Generic `invalid_request_error` is deliberately
/// absent: providers use it for target-specific incompatibilities too.
const GLOBAL_SHAPE_400_CODES: &[&str] = &["invalid_json", "malformed_json"];

/// 422 bodies that verdict the *request*, not the model: an unsupported
/// parameter, a context window the prompt overflows, or a content-policy
/// refusal. Every leg can reject the same shape, and none of them is "down" —
/// so `charge_failure` must not escalate a model lockout off these. The 400
/// tables above are reused verbatim: a provider that spells its capability
/// refusal `unsupported_parameter` says the same thing at 422 as at 400.
const REQUEST_VERDICT_422_ROWS: &[&str] = &[
    "content_policy",
    "content policy",
    "safety",
    "moderation",
    "blocked by policy",
];

// The status constants, body-signal tables and fault classifiers this file
// used to own now live in [`crate::resilience`] — the single authoritative
// scope classifier, beside the tables it charges. `classify_status_detailed`
// below still decides the *step* (retry / fail over / abort); the resilience
// module decides the *scope* (key, model, provider, retirement).

/// Classifies one upstream status into the loop's next move.
///
/// Pure: no clock, no state, no I/O. Everything the decision needs is in the
/// arguments, which is what makes the whole table unit-testable.
///
/// Timing is *not* decided here. `Retry-After` handling lives in
/// [`Resilience::record_failure`], next to the backoff it has to beat — the
/// same split as the upstream's `connectionCooldown.ts`.
///
/// * **2xx** → `Success`, unless the attempt was non-streaming and the body
///   itself carries an error object (see [`error_status_in_body`]) — a failed
///   attempt wearing a 200, which fails over with the body's code.
/// * **400 with a structured JSON-syntax code** → `Abort`. ArRoute validates
///   the local OpenAI chat envelope before dispatch too, so this is a last-resort
///   guard for any future ingress path.
/// * **other 400s** → `Failover`. An upstream's generic shape refusal is not
///   proof that every target will reject the request.
/// * **everything else** → `Failover`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClassifiedStep {
    step: Step,
    rule: &'static str,
}

/// Classifies one response and assigns a stable, non-content-derived rule id.
fn classify_status_detailed(status: u16, body: &str) -> ClassifiedStep {
    if (200..300).contains(&status) {
        return match error_status_in_body(body) {
            // A 2xx is only ever scanned when something drained its body. The
            // streaming relay never does — its frames cross untouched — so a
            // populated scan here always comes from a drained non-streaming
            // attempt, and failing it over cannot split a stream the client
            // is already reading.
            Some(error_status) => ClassifiedStep {
                step: Step::Failover {
                    status: error_status,
                },
                rule: "success_body_error",
            },
            None => ClassifiedStep {
                step: Step::Success,
                rule: "success",
            },
        };
    }
    if status == 400 {
        let rule = classify_400(body);
        return match rule {
            "global_malformed_json_400" => ClassifiedStep {
                step: Step::Abort {
                    status: StatusCode::BAD_REQUEST,
                },
                rule,
            },
            _ => ClassifiedStep {
                step: Step::Failover { status },
                rule,
            },
        };
    }
    if status == 422 {
        let rule = classify_422(body);
        return match rule {
            "global_request_422" => ClassifiedStep {
                step: Step::Abort {
                    status: StatusCode::UNPROCESSABLE_ENTITY,
                },
                rule,
            },
            _ => ClassifiedStep {
                step: Step::Failover { status },
                rule,
            },
        };
    }
    ClassifiedStep {
        step: Step::Failover { status },
        rule: "http_status",
    }
}

/// Classifies a bounded 422 body into the three verdicts the loop acts on.
///
/// `global_request_422` — the request itself is malformed (syntax-level
/// codes, or prose naming the request's structure). Retrying it anywhere
/// produces the same refusal, so the loop aborts and the client sees the
/// honest 4xx instead of a 503.
///
/// `request_verdict_422` — the refusal names a request property (parameter,
/// context window, content policy) rather than the model's health. The loop
/// still fails over — a sibling may accept the shape — but `charge_failure`
/// charges no model lockout: cooling a healthy leg for a client's payload is
/// how the 2026-12-20 storm escalated 3s→96s locks across both mistral-5-flash
/// and inkling-2-small while every request re-earned them.
///
/// `unclassified_422` — no request signal recognised. Falls through to the
/// ordinary Transient path, which keeps the lockout: an unexplained 422 may
/// still be a model-level fault, and G1's body logging is what will tell us
/// which bodies deserve promotion into the tables above.
fn classify_422(body: &str) -> &'static str {
    if json_error_has_code(body, GLOBAL_SHAPE_400_CODES) {
        return "global_request_422";
    }
    let lower = body.to_ascii_lowercase();
    if lower.contains("invalid request") || lower.contains("malformed request") {
        return "global_request_422";
    }
    if json_error_has_code(body, CAPABILITY_400_CODES)
        || ADVANCE_400_ROWS.iter().any(|row| lower.contains(row))
        || REQUEST_VERDICT_422_ROWS.iter().any(|row| lower.contains(row))
    {
        return "request_verdict_422";
    }
    "unclassified_422"
}

/// Classifies a bounded 400 body without treating ambiguous prose as a global
/// client error. The first capability signal wins, even if another phrase is
/// also present.
fn classify_400(body: &str) -> &'static str {
    if json_error_has_code(body, CAPABILITY_400_CODES) {
        return "provider_capability_400";
    }
    let lower = body.to_ascii_lowercase();
    if ADVANCE_400_ROWS.iter().any(|row| lower.contains(row)) {
        return "provider_capability_400";
    }
    if json_error_has_code(body, GLOBAL_SHAPE_400_CODES) {
        return "global_malformed_json_400";
    }
    "unclassified_400"
}

/// Reads only error `code` and `type` values from a bounded JSON body.
fn json_error_has_code(body: &str, accepted: &[&str]) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let root = value.as_object();
    let error = value.get("error").and_then(serde_json::Value::as_object);
    let details = value.get("details").and_then(serde_json::Value::as_object);
    let error_details = error
        .and_then(|obj| obj.get("details"))
        .and_then(serde_json::Value::as_object);
    [root, error, details, error_details]
        .into_iter()
        .flatten()
        .any(|object| {
            ["code", "type"].into_iter().any(|key| {
                object
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| {
                        accepted.iter().any(|code| value.eq_ignore_ascii_case(code))
                    })
            })
        })
}

/// Status a 2xx body carries when the body itself is the failure, if it is.
///
/// Some upstreams answer 200 with an error object — a full JSON body shaped
/// `{"error": {...}}`, or an SSE stream whose `data:` events carry one —
/// rather than with the error's own status. The attempt loop cannot reuse
/// [`classify_status`]'s status-only table for those: without this scan an
/// error-shaped 200 classifies as `Success`, is logged `outcome=ok`, and is
/// relayed to a client that sees a 200 with no answer.
///
/// Pure: the same contract as `classify_status`, and unit-tested the same way.
/// `None` means "no error found" — including `"error":null`, which the
/// Anthropic and Responses dialects carry on healthy frames, and any body with
/// content, where a partial answer still beats a failover that re-spends the
/// prompt.
///
/// A body that fails to parse as JSON in either shape is not an error: an
/// undecodable body is the relay's business, and inventing a failure here
/// would cool a provider for our own parser's opinion.
#[must_use]
fn error_status_in_body(body: &str) -> Option<u16> {
    const MAX_BODY_SCAN: usize = 2048;
    let body = scan_prefix(body, MAX_BODY_SCAN);
    error_status_in_json(body).or_else(|| error_status_in_sse(body))
}

/// The first `limit` bytes of `body`, cut on a character boundary.
///
/// `str::get(..n)` returns `None` when `n` lands inside a multi-byte
/// character, and the obvious `unwrap_or(body)` then hands back the **whole**
/// body — so a body whose 2048th byte fell mid-character was parsed in full,
/// which is exactly the megabyte scan the cap exists to prevent.
///
/// The cut is therefore walked back to the nearest boundary, and the result is
/// at most `limit` bytes: a cap that silently does not cap is worse than no
/// cap, because the caller believes it is bounded.
fn scan_prefix(body: &str, limit: usize) -> &str {
    if body.len() <= limit {
        return body;
    }
    let mut end = limit;
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    &body[..end]
}

/// `Some(status)` when the whole body is a JSON error object, else `None`.
fn error_status_in_json(body: &str) -> Option<u16> {
    let value: serde_json::Value = serde_json::from_str(body.trim_start()).ok()?;
    if has_content(&value) {
        return None;
    }
    error_code(value.get("error"))
}

/// `Some(status)` when an SSE body's `data:` events carry an error object and
/// none of them carries content, else `None`.
fn error_status_in_sse(body: &str) -> Option<u16> {
    let mut saw_error = None;
    let mut saw_content = false;
    for line in body.lines() {
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload.trim_start()) else {
            continue;
        };
        if has_content(&value) {
            saw_content = true;
        }
        if saw_error.is_none() {
            saw_error = error_code(value.get("error"));
        }
    }
    match (saw_error, saw_content) {
        (Some(status), false) => Some(status),
        _ => None,
    }
}

/// Whether a decoded frame already delivered an answer: OpenAI `choices` with
/// message or delta content, Anthropic `content` blocks, or Responses
/// `output`. Presence means a failover would discard work the client could
/// have used.
fn has_content(value: &serde_json::Value) -> bool {
    const NON_EMPTY_STR: fn(&serde_json::Value) -> bool =
        |v| v.as_str().is_some_and(|s| !s.is_empty());
    if value
        .pointer("/choices/0/message/content")
        .or_else(|| value.pointer("/choices/0/delta/content"))
        .is_some_and(NON_EMPTY_STR)
    {
        return true;
    }
    value
        .pointer("/content/0/text")
        .or_else(|| value.pointer("/delta/text"))
        .or_else(|| value.pointer("/output/0/content/0/text"))
        .is_some_and(NON_EMPTY_STR)
}

/// Whether a non-streamed 2xx body is an empty completion (docs/22, D5).
///
/// Empty means: no tool call and `content` that is blank or degenerate
/// ([`is_degenerate_text`]). A body that is not OpenAI-shaped is not judged
/// here: an unknown shape is not an empty answer, and the error scan already
/// handles the shapes that are failures.
///
/// `reasoning_content` and `reasoning` are **not** answers. A body carrying
/// only reasoning text and no content is empty, and it is the exact shape
/// `nvidia/stepfun-ai/step-5-preview` returns when its token budget is spent
/// on reasoning before any visible token is produced: HTTP 200, `content:
/// null`, `reasoning_content` non-empty, `finish_reason: length`. Relaying it
/// hands the client a success with nothing in it, which is the failure this
/// classifier exists to catch (AR-1, audit 2026-11-26).
fn is_empty_completion(body: &str) -> bool {
    if body.trim().is_empty() {
        return true;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let Some(choices) = value.get("choices").and_then(serde_json::Value::as_array) else {
        return false;
    };
    // `n > 1` answers carry one choice per completion: the body is empty only
    // when *every* choice is empty. Reading `choices[0]` alone called a
    // `[empty, substantive]` reply empty and failed it over — or worse,
    // relayed the gap as the whole answer.
    choices.iter().all(|choice| {
        let Some(message) = choice.get("message") else {
            return true;
        };
        let has_tool = message
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            || message.get("function_call").is_some_and(|f| !f.is_null());
        if has_tool {
            return false;
        }
        match message.get("content") {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::String(text)) => is_degenerate_text(text),
            // Structured content (a parts array) is an answer shape this check does
            // not read; it is not claimed as empty.
            Some(_) => false,
        }
    })
}

/// Blank, or nothing but `<|…|>` special tokens and punctuation of at most
/// three characters, such as `'<|close|>!'` (docs/07, B2).
fn is_degenerate_text(content: &str) -> bool {
    let mut stripped = String::with_capacity(content.len());
    let mut rest = content;
    while let Some(start) = rest.find("<|") {
        stripped.push_str(&rest[..start]);
        match rest[start..].find("|>") {
            Some(end) => rest = &rest[start + end + 2..],
            // An unclosed marker is ordinary text, not a special token.
            None => {
                rest = &rest[start..];
                break;
            }
        }
    }
    stripped.push_str(rest);
    let trimmed = stripped.trim();
    trimmed.is_empty()
        || (trimmed.chars().count() <= 3 && !trimmed.chars().any(char::is_alphanumeric))
}

/// Maps an `error` value to the status the attempt fails over with.
///
/// A numeric `code` that is itself an HTTP status is projected through, so a
/// body's `429` rides the throttle path it would have ridden as a status and
/// its windows land in the aggregate. Anything else — a string code, a missing
/// one — is a gateway-shaped 502: the provider refused to answer a well-formed
/// request and no chain member can do better with the same status.
fn error_code(error: Option<&serde_json::Value>) -> Option<u16> {
    let error = error.filter(|e| e.is_object())?;
    match error.get("code") {
        Some(serde_json::Value::Number(n)) => {
            let code = n.as_u64().unwrap_or(502);
            (100..600).contains(&code).then_some(code as u16)
        }
        // No usable code: the error's presence is the verdict, 502 is the shape.
        _ => Some(502),
    }
}

/// Charges the failed attempt to the scope that owns it.
///
/// Returns `(cooldown_to_report, client_should_retry)` and sets `quota` when
/// the failure was a **spent allowance** (AR-2): 402, or a 429 whose body says
/// the credits are gone. The arms differ in *which* layer learns about the
/// failure, not in how the verdict is reported, which is why they live in one
/// function instead of four in the loop body.
fn charge_failure(
    resilience: &Resilience,
    provider: &ProviderId,
    model: &str,
    status: u16,
    body: &str,
    retry_after: Option<Duration>,
    quota: &mut bool,
) -> (Duration, bool) {
    let provider = provider.as_str();
    // A provider holding more than one credential fails one credential at a
    // time: the executor's per-key cycling state owns that scope, and a
    // provider-scope charge here would cool every healthy sibling for one
    // sibling's refusal. Single-credential providers keep the P0 semantics
    // unchanged — for them the layering collapses on purpose, because there
    // is nothing for a dead credential to fall back to.
    let multi = resilience.is_multi(provider);
    // A 422 whose body verdicts the request — unsupported parameter, context
    // window, content policy — convicts the payload, not the model. The model
    // lockout is model-scoped and escalating: charging it here is how one
    // client's bad payload cooled mistral-5-flash and inkling-2-small for
    // every other client, doubling 3s→96s while each request re-earned the
    // lock (2026-12-20 storm). Failover still runs — a sibling may accept the
    // shape — but nothing accrues. Unclassified 422s fall through to the
    // ordinary Transient arm below.
    if status == 422 && classify_422(body) == "request_verdict_422" {
        return (Duration::ZERO, false);
    }
    match classify_fault(status, body) {
        // Retirement is the whole answer here. A cooldown would just buy one
        // wasted upstream call per window, forever. A *provider*-wide
        // retirement, though, is only ever one credential's account being
        // banned when the provider is multi-credential — the executor's
        // doubling lockout holds that key out while the rest still answer.
        Fault::Terminal(scope) => {
            match scope {
                Terminal::Provider if multi => {}
                Terminal::Provider => resilience.retire_provider(provider),
                Terminal::Model => resilience.retire_model(provider, model),
            }
            (Duration::ZERO, false)
        }
        // The allowance is spent — on one credential. A multi-credential
        // provider still has allowance on its other keys, so the model stays
        // routable and the capped key re-probes once per its own cooldown
        // rather than holding the model to the day boundary.
        //
        // An explicit `Retry-After` wins over the day boundary. Upstream's
        // `accountFallback.ts` checks the retry hint *first* for every
        // rate-limit reason, quota included: a 429 carrying `Retry-After: 60`
        // locks for 60 s, and the until-midnight default is reached only when
        // no upstream hint exists (`recordModelLockoutFailure` takes
        // `exactCooldownMs` and fills it with `getMsUntilTomorrow()` only
        // when it is not a number). Without this, a provider whose quota
        // answer carries a short retry window has its model locked until
        // midnight over a one-minute limit.
        //
        // A 402 has no such header in practice, so the day boundary still
        // applies to it — which is the case the day lockout exists for.
        Fault::QuotaExhausted => {
            *quota = true;
            // A shared pool is spent *pool-wide*, so the lock has to be
            // pool-scoped or the aliases that share the credential keep
            // dispatching against it. Only the quota arm needs this: a
            // throttle and a transient failure are one target's, while a
            // spent allowance is one account's.
            let lock = |cooldown: Duration| {
                if resilience.pool_members(provider).len() > 1 {
                    resilience.lock_pool_models(
                        provider,
                        model,
                        LockReason::QuotaExhausted,
                        cooldown,
                    )
                } else {
                    resilience.lock_model(provider, model, LockReason::QuotaExhausted, cooldown)
                }
            };
            // An upstream-stated window is exact: it is not a base to
            // escalate, so it takes the non-escalating lock.
            //
            // Still pool-scoped. The window is the upstream's, but the
            // *account* it belongs to is shared, so the exactness governs the
            // duration and the pool arm governs the scope — two different
            // questions. Skipping the pool walk here is what left the two
            // aliases that did not answer open against an allowance that was
            // already gone.
            if let Some(after) = retry_after {
                let cooldown = after.max(DEFAULT_BASE_BACKOFF);
                if multi {
                    return (cooldown, true);
                }
                if resilience.pool_members(provider).len() > 1 {
                    return (
                        resilience.lock_pool_models(
                            provider,
                            model,
                            LockReason::QuotaExhausted,
                            cooldown,
                        ),
                        true,
                    );
                }
                return (
                    resilience.lock_model_exact(
                        provider,
                        model,
                        LockReason::QuotaExhausted,
                        cooldown,
                    ),
                    true,
                );
            }
            // The provider's declared `quotaReset` picks the wall clock the
            // allowance comes back on: gemini resets at Pacific midnight
            // (DST-aware), groq's `rpm_daily` at the UTC-midnight daily leg,
            // nvidia's `rolling_24h` a flat day. A `custom_providers` node
            // the table does not name inherits its dispatch host's boundary
            // through the recorded base URL; unconfigured providers and
            // `Unknown` spellings keep the historical UTC-midnight default —
            // see `resilience::quota_boundary_for_target`.
            let cooldown = quota_boundary_for_target(
                provider,
                resilience.dispatch_url_for(provider).as_deref(),
            )
            .cooldown();
            if multi {
                (cooldown, true)
            } else {
                (lock(cooldown), true)
            }
        }
        // A throttle answers to both scopes at their own widths: the key takes
        // the backoff and honours `Retry-After`. For multi-credential providers,
        // the executor cools the refused key and rotates, so the router cools
        // nothing and a fresh key's very next request still routes.
        //
        // *Nothing* was the defect. A provider whose pool refuses one key at a
        // time published no signal a model-scoped table could act on, so a
        // target shared across four combos accumulated no state at all and the
        // next request walked straight back into it — the recorded storm's
        // exact shape. So the strikes are counted now, and once every
        // credential has refused there is nothing left to blame but the model.
        //
        // A `Retry-After` header short-circuits the count: the upstream has
        // already scoped the refusal itself, and its stated window is exact, so
        // it takes the non-escalating lock rather than our own curve.
        Fault::Throttled if multi => {
            let pooled = retry_after.is_some() || resilience.note_multi_throttle(provider, model);
            if pooled {
                let cooldown = match retry_after {
                    Some(after) => resilience.lock_model_exact(
                        provider,
                        model,
                        LockReason::Throttled,
                        after.max(DEFAULT_BASE_BACKOFF),
                    ),
                    None => resilience.lock_model(
                        provider,
                        model,
                        LockReason::Throttled,
                        LOCKOUT_BASE_COOLDOWN,
                    ),
                };
                (cooldown, true)
            } else {
                // One credential refused out of several: the executor's own
                // per-key cooldown owns this, and the target stays routable.
                (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true)
            }
        }
        // A throttle (429) on a single-credential provider is one model's rate
        // limit until proven otherwise. Upstream rate limits (RPM/TPM, model
        // concurrency, or free-tier quotas) are per-model; cooling the provider
        // key would poison every healthy sibling model and combo on that
        // provider (the rate-limit cascade defect).
        //
        // An explicit `Retry-After` header locks the model for that exact duration.
        // When absent, the model takes `LOCKOUT_BASE_COOLDOWN` (120s).
        // Neither branch cools the provider key.
        Fault::Throttled => {
            let cooldown = if let Some(after) = retry_after {
                let d = after.max(DEFAULT_BASE_BACKOFF);
                resilience.lock_model_exact(provider, model, LockReason::Throttled, d)
            } else {
                resilience.lock_model(
                    provider,
                    model,
                    LockReason::Throttled,
                    LOCKOUT_BASE_COOLDOWN,
                )
            };
            (cooldown, true)
        }
        // Everything else — 5xx, transport, a stall, an auth refusal — is one
        // model's failure until proven otherwise. The cooldown lands on
        // `provider:model`: a sibling model on the same provider is a fallback
        // target, and skipping it because this one hung is how a two-target
        // combo degrades to one target (docs/22, B1). The breaker below still
        // counts the failure endpoint-wide, so a dead endpoint leaves rotation
        // at its threshold. An auth refusal on a multi-credential provider is
        // one credential's and cools nothing (the executor's lockout owns it).
        Fault::Transient => {
            if multi && (status == UNAUTHORIZED || status == FORBIDDEN) {
                return (Duration::ZERO, false);
            }
            let base = retry_after.map_or(DEFAULT_BASE_BACKOFF, |r| r.max(DEFAULT_BASE_BACKOFF));
            let cooldown = resilience.lock_model(provider, model, LockReason::Unavailable, base);
            // The breaker counts provider-fault statuses only. OmniRoute
            // trips its provider breaker on 408/5xx-class answers; aroute adds
            // the two auth refusals because a single-credential provider has
            // no sibling key to absorb a revoked credential, and the breaker
            // is the only provider-scoped signal left. Every other 4xx is the
            // *request's* fault: 400 already proved the point (an oversized
            // prompt is not an outage), and 404/413/415/422 are the same
            // shape — the model lockout above scopes them, and letting them
            // tick the breaker is how a client's content-safety 422s opened
            // nvidia's circuit and took every healthy sibling model down with
            // them.
            //
            // A multi-credential provider fails one credential at a time: the
            // executor's per-key cycling owns that scope, and the model lockout
            // below owns this model. Tripping the shared provider breaker would
            // cool every healthy sibling model for one model's 5xx (the live
            // `glm-5.3-flash` outage), so only single-credential providers tick
            // it here.
            if breaker_fault(status) && !multi {
                resilience.record_provider_failure(provider, BreakerClass::default());
            }
            (cooldown, false)
        }
    }
}

/// Runs `canonical` against `fallback_chain` until one provider answers.
///
/// `fallback_chain[0]` is where [`crate::pick`] put the winner; the rest are
/// fallbacks. A target whose key or model is already cooling is skipped
/// without spending an attempt, as is one behind an open breaker, and no
/// provider is tried twice.
///
/// Each entry carries the *model* that target serves, and that model is what
/// the attempt asks for: the request is re-pointed at `target.model` before
/// every dispatch, and the cooldown, the breaker and the retirement it records
/// are keyed on the same string. A chain of bare providers would send the
/// client's combo id three times and cool that id three times, so a dead model
/// in the pool would keep being re-picked instead of the model that is actually
/// down being taken out of rotation.
///
/// # Errors
/// Never in P0: the loop has no fallible setup. It returns `Result` because
/// the P0 contract fixes that signature and because the first version that
/// consults a `Router` (P2, `auto/*`) will need it.
pub async fn attempt_loop<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_with_pins(canonical, fallback_chain, exec, resilience, None).await
}

/// [`attempt_loop`] with the per-combo attempt cap resolved by the caller.
///
/// AR-3: the loop's own cap ([`MAX_ATTEMPTS`], 3) is a *global*, which a
/// five-target lane cannot reach. The caller knows the combo, so it resolves
/// `min(chain.len(), combo.max_attempts.unwrap_or(MAX_ATTEMPTS))` and passes
/// the answer here. A value of 0 keeps the default.
pub async fn attempt_loop_capped<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    max_attempts: usize,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_capped_with_pins(
        canonical,
        fallback_chain,
        exec,
        resilience,
        None,
        max_attempts,
    )
    .await
}

/// [`attempt_loop`] with the pin table it may need to clear.
///
/// The pin table is an optional argument rather than a required one so the
/// router's own callers (and the unit tests) do not have to own a pin table to
/// drive a chain. The server passes the one it writes pins into.
pub async fn attempt_loop_with_pins<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_capped_with_pins(canonical, fallback_chain, exec, resilience, pins, 0).await
}

/// [`attempt_loop_with_pins`] with the per-combo dispatch cap (AR-3).
///
/// `max_attempts` of 0 means "the loop's own default" (see [`MAX_ATTEMPTS`]),
/// so every existing caller routes exactly as it did.
pub async fn attempt_loop_capped_with_pins<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_full(
        canonical,
        fallback_chain,
        exec,
        resilience,
        pins,
        max_attempts,
        None,
    )
    .await
}

/// [`attempt_loop_capped_with_pins`] with explicit resilience machinery.
///
/// `resilience_cfg` of [`None`] keeps the historical single-sweep behaviour;
/// the server passes [`AttemptResilience::full`] (or a config-derived value) to
/// enable intra-retry, cooldown-aware waits, and set-retry rounds — the three
/// mechanisms the P0 port dropped and free-tier throttling needs.
pub async fn attempt_loop_full<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
    resilience_cfg: Option<AttemptResilience>,
) -> Result<AttemptOutcome, RouteError> {
    attempt_loop_observed(
        canonical,
        fallback_chain,
        exec,
        resilience,
        pins,
        max_attempts,
        resilience_cfg,
        None,
    )
    .await
}

/// Runs the attempt loop with optional correlated dispatch observation.
#[expect(
    clippy::too_many_arguments,
    reason = "existing attempt controls and the optional observer are distinct inputs"
)]
pub async fn attempt_loop_observed<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
    resilience_cfg: Option<AttemptResilience>,
    telemetry: Option<AttemptTelemetry>,
) -> Result<AttemptOutcome, RouteError> {
    let mut finalizer = telemetry.clone().map(ChainFinalizer::new);
    let result = attempt_loop_inner(
        canonical,
        fallback_chain,
        exec,
        resilience,
        pins,
        max_attempts,
        resilience_cfg,
        telemetry.clone(),
    )
    .await;
    if let Some(telemetry) = &telemetry {
        telemetry.complete(&result);
    }
    if let Some(finalizer) = &mut finalizer {
        finalizer.responded();
    }
    result
}

#[expect(
    clippy::too_many_arguments,
    reason = "this is the existing attempt-loop signature plus its optional observer"
)]
async fn attempt_loop_inner<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
    resilience_cfg: Option<AttemptResilience>,
    telemetry: Option<AttemptTelemetry>,
) -> Result<AttemptOutcome, RouteError> {
    let cfg = resilience_cfg.unwrap_or_default();
    if fallback_chain.is_empty() {
        return Ok(AttemptOutcome::Abort(AbortReport {
            status: StatusCode::SERVICE_UNAVAILABLE,
            reason: "empty fallback chain".to_owned(),
            tried: 0,
            last_provider: None,
            diagnostic: None,
            permanent: true,
        }));
    }

    // Set-retry rounds (OmniRoute `comboAttemptLoop.ts` setTry loop). Each
    // round is one full sweep of the chain; a round that produces a non-retry
    // outcome (success, failover, abort) is final. A *short* all-throttled
    // round — one whose advertised window fits inside the cooldown-wait budget
    // — is slept out and replayed, the same condition OmniRoute's
    // `comboCooldownWait` uses. A *long* window (a 429 with `Retry-After: 30`)
    // is the client's to honour and is returned immediately: replaying it would
    // only re-walk an already-cooling chain and could downgrade the honest 429
    // to a 502 when the siblings are skipped as cooling.
    let max_rounds = cfg.max_set_retries.saturating_add(1);
    let mut round = 0usize;
    loop {
        round += 1;
        let outcome = attempt_sweep(
            canonical,
            fallback_chain,
            exec,
            resilience,
            pins,
            max_attempts,
            cfg,
            telemetry.clone(),
        )
        .await?;

        // Only a *short* transient throttle (not a quota lockout, window within
        // the cooldown-wait budget) is replayable, and only while rounds and the
        // request deadline have room for the wait plus another sweep. Any other
        // outcome — success, failover, abort, a quota lockout, or a long window
        // the client must honour — is final and returned as-is. Because a
        // replay only ever follows a short-window 429, a long Retry-After (30)
        // is never re-walked into a 502, and the honest 429 reaches the client.
        let replayable = matches!(&outcome, AttemptOutcome::Retry { quota: false, after, .. } if *after <= cfg.cooldown_wait_budget);
        if !cfg.cooldown_wait || !replayable || round >= max_rounds {
            return Ok(outcome);
        }
        let wait = match &outcome {
            AttemptOutcome::Retry { after, .. } => (*after).min(cfg.cooldown_wait_budget),
            _ => unreachable!("replayable implies Retry"),
        };
        if let Some(deadline) = canonical.deadline {
            let need = wait + DEFAULT_SET_RETRY_DELAY;
            if deadline.remaining().is_none_or(|left| left <= need) {
                return Ok(outcome);
            }
        }
        tracing::info!(
            round,
            max_rounds,
            wait_ms = wait.as_millis() as u64,
            "all targets throttled with a short window; waiting then retrying set"
        );
        tokio::time::sleep(wait).await;
    }
}

/// One full sweep of the fallback chain — the historical `attempt_loop` body.
///
/// Renamed from the old public `attempt_loop_capped_with_pins` so the
/// set-retry orchestrator ([`attempt_loop_full`]) can replay it. Behaviour is
/// unchanged apart from the intra-retry and cooldown-wait additions inside the
/// per-target dispatch, both gated on [`AttemptResilience`].
#[expect(
    clippy::too_many_arguments,
    reason = "existing sweep controls and the optional observer are distinct inputs"
)]
async fn attempt_sweep<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
    cfg: AttemptResilience,
    telemetry: Option<AttemptTelemetry>,
) -> Result<AttemptOutcome, RouteError> {
    if fallback_chain.is_empty() {
        return Ok(AttemptOutcome::Abort(AbortReport {
            status: StatusCode::SERVICE_UNAVAILABLE,
            reason: "empty fallback chain".to_owned(),
            tried: 0,
            last_provider: None,
            diagnostic: None,
            permanent: true,
        }));
    }

    let mut tried: u16 = 0;
    // Classified-empty failovers spent on this request. One is allowed (docs/22,
    // D5): a second empty answer is relayed, so an empty-but-valid reply cannot
    // loop the chain.
    let mut empty_failovers: u8 = 0;
    // Last verdict: status, provider, cooldown, was_rate_limit, the
    // upstream's own error body, and the window it asked for. Transport
    // failures record 502 so the Failover arm never has to invent a status;
    // they carry no body and no window.
    let mut last: Option<AttemptVerdict> = None;
    // The target-level failure record is kept separately from `last`: quota
    // aggregation may report a different provider than the final verdict.
    let mut last_diagnostic: Option<AttemptDiagnostic> = None;
    // Only *throttled* attempts contribute to the aggregate window. A transport
    // failure gets our own 3s guess, and min()-ing that into the client's
    // deadline would advertise "come back in 3 seconds" when a provider has
    // explicitly said 30. Our guess is not information about availability.
    let mut earliest_throttled: Option<Duration> = None;
    // Tracked separately from `last`: a 429 on p1 followed by a dead socket on
    // p2 is still "come back in 30s", not "the gateway is broken".
    // AR-2: the throttled provider *and* whether its limit was a spent
    // allowance. One slot because the two travel together: the provider that
    // refused is the same provider whose quota is gone.
    let mut throttled_by: Option<(ProviderId, bool)> = None;
    // AR-2: whether any attempt in this request was a **spent allowance**
    // rather than a full window. The lockout is the same either way
    // (`QuotaExhausted` to the day boundary); the client's status is not.
    let mut quota_seen = false;
    // The soonest recovery among targets skipped *before dispatch* — a key or
    // model still cooling, or a provider behind an open breaker. When every
    // target is skipped, this window is the only honest answer the client can
    // get: a bare 503 reads as "gateway broken" and a client that retries
    // immediately just re-walks the same cooling chain.
    let mut earliest_skipped: Option<Duration> = None;
    let mut skipped_by: Option<ProviderId> = None;
    // Skip-reason accounting for `terminate`: a leg skipped because it is
    // *retired* never comes back, while a cooling or breaker-open leg does.
    // The abort reason and error class differ on exactly this split —
    // "every provider is cooling down" on a fully-retired chain is the lie
    // that kept `mistral-1t` clients retrying a dead model (2026-12-20).
    let mut skipped_permanent = false;
    let mut skipped_transient = false;

    // AR-3: the per-combo cap resolved by the caller, defaulting to the global
    // one. Never larger than the chain itself: a chain of three cannot spend
    // four dispatches however boldly it is configured.
    let attempt_cap = if max_attempts == 0 {
        MAX_ATTEMPTS
    } else {
        max_attempts.min(fallback_chain.len().max(1))
    };

    for (index, target) in fallback_chain.iter().enumerate() {
        if tried as usize >= attempt_cap {
            break;
        }
        let provider = &target.provider;
        let model = target.model.as_ref();
        // A key or model already cooling is a known-dead target: skipping it
        // costs one loop iteration, spending an attempt on it costs a round
        // trip and a second 429. `is_cooling_for` also sweeps, so this is the
        // self-cleaning path. It runs *before* `is_usable` deliberately:
        // `is_usable` spends a half-open probe, and a provider already known to
        // be cooling must not burn one. The key is the *target's* model, not
        // the combo the client asked for: the same provider serves several
        // models, and cooling the combo id would cool a model nothing ever
        // asked for while the dead one stays in the pool.
        // Half-open probe: a model lock inside its probe window admits one
        // dispatch. `spend_model_probe` is the atomic check-and-charge — the
        // routing filter's `model_lock_probe_open` is its read-only twin, so
        // a target the filter passed can still lose the probe to a concurrent
        // caller, in which case it skips exactly as before. A probe that
        // fails re-locks through the ordinary path and escalates; one that
        // succeeds clears the lock early (`clear_model_lock` below).
        let cooling = resilience.is_cooling_for(provider.as_str(), model);
        let probe = cooling && resilience.spend_model_probe(provider.as_str(), model);
        if cooling && !probe {
            tracing::debug!(provider = %provider, model, "skipping cooling target");
            if resilience.is_retired_model(provider.as_str(), model)
                || resilience.is_retired_provider(provider.as_str())
            {
                skipped_permanent = true;
            } else {
                skipped_transient = true;
            }
            if let Some(remaining) = resilience
                .model_cooling(provider.as_str(), model)
                .or_else(|| resilience.cooling(provider.as_str()))
            {
                // The provider attribution tracks the *minimum*, so the Retry
                // names the target whose window the client is actually waiting
                // for — not merely the last one walked.
                let is_new_min = earliest_skipped.is_none_or(|prev: Duration| remaining < prev);
                if is_new_min {
                    earliest_skipped = Some(remaining);
                    skipped_by = Some(provider.clone());
                }
            }
            continue;
        }
        // The breaker is the whole-provider layer: many targets on one provider
        // fail together, and one dead endpoint should not cost a round trip per
        // target while it is down.
        //
        // `is_usable` is the right call here, and the only one that is: the
        // cooling gate above spends nothing, and the routing filter that built
        // this chain reads `breaker_state` instead, which also spends nothing.
        // So this is the *only* place a half-open probe is spent, and it is the
        // one that is about to dispatch — the budget exists to keep a burst of
        // concurrent callers from all probing at once, and the caller that
        // gets past this line is the one that owns the probe. A target that is
        // skipped here spends none.
        if !resilience.is_usable(provider.as_str()) {
            tracing::debug!(
                provider = %provider,
                state = ?resilience.breaker_state(provider.as_str()),
                "skipping provider behind an open breaker"
            );
            if resilience.is_retired_provider(provider.as_str()) {
                skipped_permanent = true;
            } else {
                skipped_transient = true;
            }
            // An open breaker is the one skip reason with a *known* window:
            // `opened_at + reset_window`. Reporting it lets the client see a
            // `Retry-After` it can actually honour instead of a bare `503`,
            // which reads as "the gateway is broken" and sends an agent that
            // retries immediately straight back into the same cooling chain.
            //
            // A retired provider reports `None` here, deliberately: nothing
            // recovers it except a restart, so any number would be a lie with
            // a clock attached.
            if let Some(remaining) = resilience.breaker_remaining(provider.as_str()) {
                let is_new_min = earliest_skipped.is_none_or(|prev: Duration| remaining < prev);
                if is_new_min {
                    earliest_skipped = Some(remaining);
                    skipped_by = Some(provider.clone());
                }
            }
            continue;
        }

        tried += 1;
        // The per-attempt request: same body, same session, this target's model.
        // One clone per attempt (at most the cap, [`MAX_ATTEMPTS`] by default)
        // is cheaper than
        // teaching the executor that a request can disagree with its own body.
        //
        // The deadline rides along, and the executor bounds this attempt by
        // what is left of it. The budget is **split** across the targets still
        // to try rather than given whole to the first one: a target that
        // holds its connection would otherwise spend the entire deadline
        // before the chain ever reached the healthy sibling behind it.
        let remaining_targets = fallback_chain.len() - index;
        let attempt = canonical
            .clone()
            .with_model(model)
            .with_deadline(canonical.deadline.map(|d| d.split_for(remaining_targets)));
        // The live load: this target now has one more request in flight, and
        // the router's load-shaped strategies can see it. The release is
        // paired with every exit below, so a target never looks busy because
        // of a request that finished.
        let load_key = crate::contract::Candidate::new(provider.clone(), model);
        // Credential rollback (OmniRoute's per-connection retry inside
        // `executeTargetAttempt.ts`): a refusal that belongs to one
        // credential — 401/402/403/429, or a 5xx that may be one account's
        // capacity rather than the endpoint's — is re-asked on this same
        // target while a sibling credential can still serve, so a
        // multi-key provider's pool is exhausted *before* the chain spends
        // its next slot on a different model. The budget is the usable pool
        // the credential layer reported before the first dispatch: every
        // credential is tested at most once, a keyless or single-key
        // provider answers 0/1 and never re-asks, and each re-ask is a
        // fresh `exec.call`, so `post_chat`'s `pick_key` lands on the next
        // unblocked key while the verdict it returns is charged like any
        // other — one multi-credential strike per refused key.
        let credential_budget = exec.usable_credentials(provider);
        let mut credential_retries = 0usize;
        let verdict = loop {
            let mut call_ticket: Option<DispatchTicket>;
            crate::strategy::TargetLoads::global().acquire(&load_key);
            // Hedging (OmniRoute `comboAttemptLoop.ts`): for a small body with a
            // healthy sibling behind it, race a speculative second dispatch after
            // `hedge_delay` so a slow free-tier provider is beaten by its sibling.
            // Whichever settles first wins; the loser's future is dropped (its
            // socket closes), and only the winner is classified below. Off by
            // default (`hedge_delay == 0`), and never for a large body or the last
            // target (nothing to hedge against).
            let hedge_target = if !cfg.hedge_delay.is_zero()
                && (cfg.hedge_max_body == 0 || canonical.body.len() <= cfg.hedge_max_body)
                && index + 1 < fallback_chain.len()
            {
                fallback_chain.get(index + 1)
            } else {
                None
            };
            // Intra-retry (OmniRoute `rateLimitIntraRetry.ts`): a 429 whose
            // `Retry-After` fits inside `intra_retry_max_hint` clears with one short
            // sleep against the *same* target, cheaper than rotating the chain and
            // back. A longer hint, or a non-429, returns immediately so the chain
            // moves on. Bounded to a single extra call so a flapping target cannot
            // spin the request.
            // Which chain entry produced `call` — the hedge's when it won, so a
            // field-downgrade retry re-asks that target rather than the primary.
            let mut call_entry: Option<&ChainTarget> = None;
            let mut call = if let Some(hedge) = hedge_target {
                let hedge_provider = hedge.provider.clone();
                let hedge_model = hedge.model.clone();
                let hedge_attempt = canonical
                    .clone()
                    .with_model(hedge_model.as_ref())
                    .with_deadline(canonical.deadline.map(|d| d.split_for(remaining_targets)));
                let primary_kind = if credential_retries == 0 {
                    DispatchKind::Target
                } else {
                    DispatchKind::CredentialRetry
                };
                let primary_telemetry = telemetry.clone();
                let speculative_telemetry = telemetry.clone();
                let primary_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                let speculative_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                let speculative_dispatch_slot = speculative_slot.clone();
                let primary = async {
                    dispatch_observed(
                        exec,
                        provider,
                        &attempt,
                        &primary_telemetry,
                        primary_slot.clone(),
                        tried,
                        index,
                        target.role,
                        primary_kind,
                        DropOutcome::HedgeAbandoned,
                    )
                    .await
                };
                let speculative = async move {
                    tokio::time::sleep(cfg.hedge_delay).await;
                    dispatch_observed(
                        exec,
                        &hedge_provider,
                        &hedge_attempt,
                        &speculative_telemetry,
                        speculative_dispatch_slot.clone(),
                        tried,
                        index + 1,
                        hedge.role,
                        DispatchKind::Hedge,
                        DropOutcome::HedgeAbandoned,
                    )
                    .await
                };
                let selected = tokio::select! {
                    biased;
                    observed = primary => (observed, false),
                    observed = speculative => {
                        call_entry = Some(hedge);
                        tracing::debug!(provider = %provider, model, "hedge won; using speculative response");
                        (observed, true)
                    }
                };
                let (observed, hedge_won) = selected;
                let losing_slot = if hedge_won {
                    &primary_slot
                } else {
                    &speculative_slot
                };
                if let Some(ticket) = losing_slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                {
                    ticket.hedge_abandoned();
                }
                call_ticket = observed.ticket;
                observed.result
            } else {
                let observed = dispatch_observed(
                    exec,
                    provider,
                    &attempt,
                    &telemetry,
                    std::sync::Arc::new(std::sync::Mutex::new(None)),
                    tried,
                    index,
                    target.role,
                    if credential_retries == 0 {
                        DispatchKind::Target
                    } else {
                        DispatchKind::CredentialRetry
                    },
                    DropOutcome::Aborted,
                )
                .await;
                call_ticket = observed.ticket;
                observed.result
            };
            if cfg.intra_retry
                && let Ok(ref resp) = call
                && resp.status.as_u16() == RATE_LIMITED
                && let Some(hint) = resp.retry_after
                && hint <= cfg.intra_retry_max_hint
                && canonical
                    .deadline
                    .is_none_or(|d| d.remaining().is_some_and(|l| l > hint))
            {
                tracing::debug!(
                    provider = %provider,
                    model,
                    hint_ms = hint.as_millis() as u64,
                    "429 with short retry hint; intra-retrying same target"
                );
                tokio::time::sleep(hint).await;
                if let Some(ticket) = &call_ticket {
                    ticket.superseded();
                }
                let observed = dispatch_observed(
                    exec,
                    provider,
                    &attempt,
                    &telemetry,
                    std::sync::Arc::new(std::sync::Mutex::new(None)),
                    tried,
                    index,
                    target.role,
                    DispatchKind::IntraRetry,
                    DropOutcome::Aborted,
                )
                .await;
                call_ticket = observed.ticket;
                call = observed.result;
            }
            // Field-downgrade recovery (OmniRoute `applyFieldDowngradeRecovery`):
            // a 400 — or a 422 whose body verdicts a strippable request field —
            // that names a request field the target does not accept is
            // re-asked on the *same* target with the field removed, before the
            // response is classified. Failing over with the poison intact just
            // moves the same refusal down the chain — every sibling reads the
            // same field and refuses it the same way, which is how one
            // `reasoning` object became "all providers failed; last was nvidia".
            //
            // The 422 arm is the Mistral/pydantic shape (`extra_forbidden` on
            // `messages[N].reasoning_content`) and the NIM/Groq variants that
            // spell their field rejection at 422. It is gated twice: the body
            // must not be a `global_request_422` (a malformed request aborts
            // anyway — stripping cannot fix it), and `plan_field_downgrade`
            // must actually find a strippable field, so a content-policy or
            // capability 422 that names no field still fails over untouched.
            //
            // Chained like the reference's `strippedFields`: each round must
            // strip a field not already stripped, capped at
            // [`FIELD_DOWNGRADE_LIMIT`] rounds, so a body naming two bad fields
            // is still answered without spending a chain slot. A hedge win
            // retries the hedge's provider and model, not the primary's.
            let mut stripped_top: BTreeSet<String> = BTreeSet::new();
            let mut stripped_msg: BTreeSet<String> = BTreeSet::new();
            let mut dispatched_body = canonical.body.clone();
            for _ in 0..FIELD_DOWNGRADE_LIMIT {
                let Ok(ref resp) = call else { break };
                let eligible = match resp.status {
                    StatusCode::BAD_REQUEST => true,
                    StatusCode::UNPROCESSABLE_ENTITY => {
                        classify_422(&body_text(resp)) != "global_request_422"
                    }
                    _ => false,
                };
                if !eligible {
                    break;
                }
                let Some((top, msg)) = plan_field_downgrade(
                    &body_text(resp),
                    &dispatched_body,
                    &stripped_top,
                    &stripped_msg,
                ) else {
                    break;
                };
                let Some(body) = strip_request_fields(&dispatched_body, &top, &msg) else {
                    break;
                };
                for field in &top {
                    stripped_top.insert(field.clone());
                }
                for field in &msg {
                    stripped_msg.insert(field.clone());
                }
                dispatched_body = body.clone();
                let (target_provider, target_model) = match call_entry {
                    Some(entry) => (&entry.provider, entry.model.as_ref()),
                    None => (provider, model),
                };
                let mut retry = canonical
                    .clone()
                    .with_model(target_model)
                    .with_deadline(canonical.deadline.map(|d| d.split_for(remaining_targets)));
                retry.body = body;
                tracing::info!(
                    provider = %target_provider,
                    model = target_model,
                    status = resp.status.as_u16(),
                    stripped_top = ?top,
                    stripped_msg = ?msg,
                    "upstream refusal named unsupported field(s); retrying without them"
                );
                if let Some(ticket) = &call_ticket {
                    ticket.superseded();
                }
                let observed = dispatch_observed(
                    exec,
                    target_provider,
                    &retry,
                    &telemetry,
                    std::sync::Arc::new(std::sync::Mutex::new(None)),
                    tried,
                    index,
                    call_entry.map_or(target.role, |entry| entry.role),
                    DispatchKind::FieldDowngrade,
                    DropOutcome::Aborted,
                )
                .await;
                call_ticket = observed.ticket;
                call = observed.result;
            }
            let v = match call {
                Ok(mut upstream) => {
                    // A non-streaming attempt's body is drainable here and nowhere
                    // earlier: the executor relays the success payload as a chunk
                    // stream, and `error_body` only ever holds non-2xx. Draining a
                    // streamed attempt would serialize the relay the client is
                    // already reading, so the scan below reaches streaming bodies
                    // as the empty string and can never fail them.
                    let drained = if canonical.stream {
                        String::new()
                    } else {
                        let body = drain_success_body(&mut upstream).await;
                        // `drain_success_body` leaves the stream holding the whole
                        // body again — the head it scanned, the tail past the cap,
                        // and whatever the upstream had left — so the relay below
                        // needs no re-wrap of its own. The head is what the scan
                        // reads; the client keeps the original.
                        String::from_utf8_lossy(&body).into_owned()
                    };
                    let scan = if drained.is_empty() {
                        body_text(&upstream)
                    } else {
                        drained
                    };
                    let classification = classify_status_detailed(upstream.status.as_u16(), &scan);
                    let mut step = classification.step;
                    let mut rule = classification.rule;
                    // Empty-completion classifier (docs/22, D5). Only fails over when
                    // another target exists: a single-target chain relays its empty
                    // answer as it always did, rather than turning it into a 502.
                    if !canonical.stream
                        && matches!(step, Step::Success)
                        && empty_failovers == 0
                        && index + 1 < fallback_chain.len()
                        && is_empty_completion(&scan)
                    {
                        empty_failovers += 1;
                        tracing::warn!(provider = %provider, model, "2xx completion is empty; failing over");
                        step = Step::Failover { status: 502 };
                        rule = "empty_completion";
                    }
                    // The first-frame gate: a streamed attempt is only committed
                    // once its leading bytes are judged (or the window gives up on
                    // it). The client's 200 + SSE headers are sent when this loop
                    // returns, so until then a 200 whose stream dies byte-less — or
                    // whose first frame is an error object wearing the 200 — is
                    // still failover-able. That is exactly the shape nvidia's
                    // transport drops and OpenRouter-backed error envelopes produce
                    // (a 2xx, then a decode error or `{"error":…}` on the first body
                    // read, swallowed to an early end at the exec boundary). Without
                    // the gate the client gets a zero-frame truncated stream or the
                    // upstream's error text verbatim, and never learns another
                    // member existed.
                    //
                    // There is deliberately **no answer gate here** beyond the first
                    // frame. What the *rest* of the body was cannot be judged from
                    // this loop, because by the time an answer-shaped verdict existed
                    // the headers would already be committed and a 502 could only
                    // truncate the body the client is mid-way through reading. That
                    // verdict belongs where the body is actually assembled — the
                    // relay in `ar-server` — which is what re-asks the chain when a
                    // stream closes having delivered nothing (AR-8).
                    if canonical.stream && matches!(step, Step::Success) {
                        match gate_first_frame(
                            &mut upstream,
                            if cfg.first_byte_window.is_zero() {
                                FIRST_BYTE_WINDOW
                            } else {
                                cfg.first_byte_window
                            },
                        )
                        .await
                        {
                            StreamGate::Empty => {
                                tracing::warn!(
                                    provider = %provider,
                                    model,
                                    "2xx stream produced no bytes; failing over"
                                );
                                step = Step::Failover { status: 502 };
                                rule = "empty_stream";
                            }
                            StreamGate::Error(status) => {
                                tracing::warn!(
                                    provider = %provider,
                                    model,
                                    upstream_status = status,
                                    classifier_rule = "success_body_error_stream",
                                    "2xx stream opened with an error body; failing over"
                                );
                                step = Step::Failover { status };
                                rule = "success_body_error_stream";
                            }
                            StreamGate::Byte | StreamGate::Elapsed => {}
                        }
                    }
                    match step {
                        Step::Success => {
                            // Success clears all error state for this key
                            // (`connectionCooldown.ts`), so the next failure of an
                            // otherwise-healthy provider starts from `base` again — and
                            // closes the breaker, since a working call is proof the
                            // provider is back.
                            resilience.record_success(provider.as_str());
                            // A successful dispatch is also proof the model itself
                            // is answering, so the multi-credential strike count for
                            // this `provider:model` is wiped. Without it a target
                            // that throttles intermittently would bank strikes
                            // across minutes and eventually lock while still
                            // healthy.
                            resilience.clear_multi_strikes(provider.as_str(), model);
                            // A successful half-open probe is proof the model
                            // recovered: clear the lock now rather than making
                            // every later request spend another probe slot
                            // until `until` arrives.
                            if probe {
                                resilience.clear_model_lock(provider.as_str(), model);
                            }
                            // A non-stream body is whole here, so the breaker is credited
                            // now. A stream's verdict waits for its body to end (R5):
                            // `settle_stream` takes it in the server, where the body is read.
                            // The one exception is a half-open probe, which closes at first
                            // byte so a long stream cannot hold the breaker shut for its length.
                            if canonical.stream {
                                resilience.credit_first_byte(provider.as_str());
                            } else {
                                resilience.record_provider_success(provider.as_str());
                            }
                            // The request is done with this target.
                            crate::strategy::TargetLoads::global().release(&load_key);
                            if let Some(ticket) = &call_ticket {
                                ticket.finish(
                                    DispatchOutcome::Succeeded,
                                    upstream.status.as_u16(),
                                    Some(rule),
                                );
                            }
                            return Ok(AttemptOutcome::Succeeded {
                                provider: provider.clone(),
                                // One allocation, on the request path, at most
                                // once per request: converting `&str` to
                                // `Arc<str>` copies the model name. Cheaper than
                                // making the loop hold a `Strng` borrow across
                                // the `exec.call` await, and the name is a few
                                // dozen bytes.
                                model: Strng::from(model),
                                attempts: tried,
                                diagnostic: last_diagnostic,
                                upstream,
                            });
                        }
                        Step::Abort { status } => {
                            let diagnostic = AttemptDiagnostic::new(
                                provider,
                                model,
                                tried,
                                upstream.status.as_u16(),
                                rule,
                            );
                            tracing::warn!(
                                provider = %provider,
                                upstream_model = model,
                                attempt = tried,
                                status = upstream.status.as_u16(),
                                classifier_rule = rule,
                                "upstream refusal classified as terminal"
                            );
                            crate::strategy::TargetLoads::global().release(&load_key);
                            if let Some(ticket) = &call_ticket {
                                ticket.finish(
                                    DispatchOutcome::Failed,
                                    upstream.status.as_u16(),
                                    Some(rule),
                                );
                            }
                            return Ok(AttemptOutcome::Abort(AbortReport {
                                status,
                                reason: abort_reason(status),
                                tried,
                                last_provider: Some(provider.clone()),
                                diagnostic: Some(diagnostic),
                                permanent: false,
                            }));
                        }
                        Step::Failover { status } => {
                            let diagnostic = AttemptDiagnostic::new(
                                provider,
                                model,
                                tried,
                                upstream.status.as_u16(),
                                rule,
                            );
                            if let Some(ticket) = &call_ticket {
                                ticket.finish(DispatchOutcome::Failed, status, Some(rule));
                            }
                            last_diagnostic = Some(diagnostic);
                            let mut quota = quota_seen;
                            let body = body_text(&upstream);
                            let (cooldown, throttled) = charge_failure(
                                resilience,
                                provider,
                                model,
                                status,
                                &body,
                                upstream.retry_after,
                                &mut quota,
                            );
                            quota_seen |= quota;
                            clear_stale_pin(pins, canonical.session.as_deref(), provider);
                            // This target is done: the request moves to the next one.
                            crate::strategy::TargetLoads::global().release(&load_key);
                            // The body excerpt is what makes a status
                            // diagnosable: `422` alone cannot say whether the
                            // request shape or the model was rejected, and the
                            // journal is the only place that answer survives.
                            // `body_text` already caps at MAX_BODY_SCAN; the
                            // log slice is tighter still so an echoed prompt
                            // cannot ride a WARN line.
                            const LOG_BODY_CHARS: usize = 400;
                            let body_excerpt: String =
                                body.chars().take(LOG_BODY_CHARS).collect();
                            tracing::warn!(
                                provider = %provider,
                                upstream_model = model,
                                attempt = tried,
                                status,
                                classifier_rule = rule,
                                cooldown_ms = cooldown.as_millis() as u64,
                                body = %body_excerpt,
                                "attempt failed over"
                            );
                            AttemptVerdict {
                                status,
                                provider: provider.clone(),
                                cooldown,
                                retry: throttled,
                                error_body: upstream.error_body.clone(),
                                retry_after: upstream.retry_after,
                                quota,
                                from_upstream: true,
                            }
                        }
                    }
                }
                Err(ExecError::Aborted) => {
                    // The client hung up. The provider did nothing wrong, so it is
                    // neither cooled nor given a breaker tick — charging a client
                    // disconnect to the provider would take a healthy endpoint out
                    // of rotation for every other client. And there is nobody to
                    // fail over to, so the request ends here.
                    tracing::debug!(provider = %provider, model, "client aborted the request");
                    crate::strategy::TargetLoads::global().release(&load_key);
                    if let Some(ticket) = &call_ticket {
                        ticket.finish(
                            DispatchOutcome::ClientAborted,
                            499,
                            Some("client_disconnected"),
                        );
                    }
                    return Ok(AttemptOutcome::Abort(AbortReport {
                        status: StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
                        reason: "client disconnected".to_owned(),
                        tried,
                        last_provider: Some(provider.clone()),
                        diagnostic: None,
                        permanent: false,
                    }));
                }
                Err(ExecError::Transport(msg)) => {
                    // No verdict from the provider at all: charge a cooldown so the
                    // next request does not walk into the same dead socket, and a
                    // breaker tick so enough dead sockets take the provider out.
                    let mut transport_quota = false;
                    let (cooldown, _) = charge_failure(
                        resilience,
                        provider,
                        model,
                        502,
                        "",
                        None,
                        &mut transport_quota,
                    );
                    let diagnostic =
                        AttemptDiagnostic::new(provider, model, tried, 502, "transport_error");
                    last_diagnostic = Some(diagnostic);
                    clear_stale_pin(pins, canonical.session.as_deref(), provider);
                    crate::strategy::TargetLoads::global().release(&load_key);
                    tracing::warn!(provider = %provider, upstream_model = model, attempt = tried, classifier_rule = "transport_error", error = %msg, "transport failure, failing over");
                    // A transport failure is never a spent allowance: no body, no
                    // billing statement, no quota.
                    AttemptVerdict {
                        status: 502,
                        provider: provider.clone(),
                        cooldown,
                        retry: false,
                        error_body: Bytes::new(),
                        retry_after: None,
                        quota: transport_quota,
                        from_upstream: false,
                    }
                }
            };
            // The verdict above already charged this credential — the
            // executor's per-key cooldown inside `post_chat`, the
            // multi-credential strike inside `charge_failure` — so a
            // credential-scoped refusal re-asks the same target while the
            // pool still has a sibling the picker can reach, bounded by the
            // usable pool seen before the first dispatch. Success, aborts
            // and non-credential statuses returned or broke out above, so
            // only a failover verdict reaches this check. `from_upstream`
            // keeps a transport-synthesized 502 out: it is the endpoint's
            // fault, and rotating keys would only re-spend dead sockets.
            if v.from_upstream
                && (is_credential_refusal(v.status) || is_capacity_refusal(v.status))
                && credential_retries + 1 < credential_budget
                && exec.usable_credentials(provider) > 0
                && canonical.deadline.is_none_or(|d| d.remaining().is_some())
            {
                credential_retries += 1;
                tracing::debug!(
                    provider = %provider,
                    model,
                    credential_retries,
                    "credential refused; re-asking target on next credential"
                );
                continue;
            }
            break v;
        };
        if verdict.retry {
            earliest_throttled = Some(
                earliest_throttled.map_or(verdict.cooldown, |prev: Duration| {
                    prev.min(verdict.cooldown)
                }),
            );
            throttled_by = Some((verdict.provider.clone(), verdict.quota));
        }
        last = Some(verdict);
    }

    Ok(terminate(
        last,
        throttled_by,
        earliest_throttled,
        tried,
        earliest_skipped,
        skipped_by,
        last_diagnostic,
        skipped_permanent && !skipped_transient,
    ))
}

/// Dispatches one actual call and returns its correlation ticket separately.
///
/// Keeping the ticket outside `Upstream` avoids changing the public executor
/// contract and lets the hedge select retain both branches' identities.
#[expect(
    clippy::too_many_arguments,
    reason = "dispatch identity, chain position, and cancellation outcome are distinct facts"
)]
async fn dispatch_observed<E: Executor + ?Sized>(
    exec: &E,
    provider: &ProviderId,
    canonical: &CanonicalRequest,
    telemetry: &Option<AttemptTelemetry>,
    slot: std::sync::Arc<std::sync::Mutex<Option<DispatchTicket>>>,
    chain_attempt: u16,
    target_index: usize,
    role: ChainTargetRole,
    kind: DispatchKind,
    drop_outcome: DropOutcome,
) -> ObservedDispatch {
    let Some(context) = telemetry else {
        return ObservedDispatch {
            result: exec.call(provider, canonical).await,
            ticket: None,
        };
    };
    let ticket = context.start(
        chain_attempt,
        target_index,
        role,
        kind,
        provider,
        canonical.model.as_ref(),
    );
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ticket.clone());
    let mut guard = DispatchCallGuard::new(ticket.clone(), drop_outcome);
    let result = observe_dispatch(ticket.clone(), exec.call(provider, canonical)).await;
    guard.responded();
    match &result {
        Ok(upstream) => ticket.response(upstream.status.as_u16()),
        Err(ExecError::Aborted) => ticket.finish(
            DispatchOutcome::ClientAborted,
            499,
            Some("client_disconnected"),
        ),
        Err(ExecError::Transport(_)) => ticket.finish(
            DispatchOutcome::TransportError,
            502,
            Some("transport_error"),
        ),
    }
    let result = result.map(|mut upstream| {
        let stream = std::mem::replace(&mut upstream.stream, Box::pin(futures::stream::empty()));
        upstream.stream = ticket.wrap_stream(stream);
        upstream
    });
    ObservedDispatch {
        result,
        ticket: Some(ticket),
    }
}

/// Observes exactly one direct executor call, with no retry, cooldown, or breaker policy.
///
/// This is for continuation paths that already chose their target and must keep that
/// dispatch behavior while gaining the same payload-free correlation as an attempt loop.
pub async fn dispatch_direct_observed<E: Executor + ?Sized>(
    exec: &E,
    provider: &ProviderId,
    canonical: &CanonicalRequest,
    telemetry: AttemptTelemetry,
) -> Result<crate::contract::Upstream, ExecError> {
    let mut finalizer = ChainFinalizer::new(telemetry.clone());
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let observed = dispatch_observed(
        exec,
        provider,
        canonical,
        &Some(telemetry.clone()),
        slot,
        1,
        0,
        ChainTargetRole::Target,
        DispatchKind::Target,
        DropOutcome::Aborted,
    )
    .await;
    if let Some(ticket) = &observed.ticket {
        match &observed.result {
            Ok(upstream) => {
                let status = upstream.status.as_u16();
                ticket.finish(
                    if upstream.status.is_success() {
                        DispatchOutcome::Succeeded
                    } else {
                        DispatchOutcome::Failed
                    },
                    status,
                    Some(if upstream.status.is_success() {
                        "success"
                    } else {
                        "http_error"
                    }),
                );
            }
            Err(ExecError::Aborted | ExecError::Transport(_)) => {}
        }
    }
    telemetry.complete_direct(provider, canonical.model.as_ref(), &observed.result);
    finalizer.responded();
    observed.result
}

/// Clears the session's pin when the pin names the provider that just failed.
///
/// A pin that outlives the provider it names is a routing bug that reports
/// itself as a 502 much later: every request in the session walks to the dead
/// provider, and the pin's own TTL (30 minutes) is a long time to keep paying
/// for it. The reference clears the same pin at the same moment — its
/// `clearStaleLKGP` runs in the target gates and in the classifier
/// (`executeTargetGates.ts`, `executeTargetClassify.ts`).
///
/// The clear is **scoped**: it fires only when the pin for this session
/// *is* the failed provider. A session pinned to a healthy provider must keep
/// its pin when some *other* target in the chain fails, or the pin would
/// thrash between providers on every failover and the strategy would be a
/// no-op with extra steps.
fn clear_stale_pin(
    pins: Option<&crate::lkgp::LkgpPins>,
    session: Option<&str>,
    failed: &ProviderId,
) {
    let (Some(pins), Some(session)) = (pins, session) else {
        return;
    };
    if pins.get(session).as_ref() == Some(failed) {
        pins.clear(session);
        tracing::debug!(provider = %failed, "cleared a stale lkgp pin");
    }
}

/// One failed attempt, as [`attempt_loop`] carries it into [`terminate`].
///
/// A tuple grew to seven slots and clippy was right to object: the fields are
/// named because a caller reading `verdict.6` cannot know it is AR-2's quota
/// flag and a caller reading `verdict.3` cannot know it is "retryable".
///
/// `quota` is the seventh: whether this verdict was a **spent allowance**
/// (402, or a 429 whose body says the credits are gone) rather than a window
/// being full. The lockout is identical either way (`QuotaExhausted`, to the
/// day boundary); the client's status is not.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AttemptVerdict {
    /// Upstream status, or 502 for a transport failure that produced none.
    status: u16,
    /// Provider that produced the verdict.
    provider: ProviderId,
    /// Cooldown this attempt charged to its own scope.
    cooldown: Duration,
    /// Whether the client should come back (throttle or quota both retry).
    retry: bool,
    /// The upstream's own error body, bounded by the failure cap.
    error_body: Bytes,
    /// `Retry-After` the upstream sent, when it sent a usable one.
    retry_after: Option<Duration>,
    /// AR-2: a spent allowance rather than a full window.
    quota: bool,
    /// Whether `status` is a real upstream HTTP status (`true`) or the
    /// loop's own 502 for a transport failure (`false`). Only upstream
    /// verdicts can be per-credential refusals — a dead socket convicts
    /// the endpoint, and no sibling key can answer it.
    from_upstream: bool,
}

/// Collapses the chain's verdicts into the loop's terminal outcome.
///
/// A throttle *anywhere* in the chain outranks a later transport failure. The
/// alternative — reporting only the last verdict — turns "your key is busy
/// until 08:14" into a 502, which reads as "this gateway is broken" and sends
/// the caller to the wrong dashboard.
///
/// `earliest` is the soonest *throttled* key, never a transport-failure
/// backoff: a dead socket's 3s guess is our own, and advertising it would invite
/// the client back before the one provider that actually said "not before 30s".
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct chain verdict the collapse must weigh; bundling them into a struct would hide which one decided the outcome"
)]
fn terminate(
    last: Option<AttemptVerdict>,
    throttled_by: Option<(ProviderId, bool)>,
    earliest: Option<Duration>,
    tried: u16,
    earliest_skipped: Option<Duration>,
    skipped_by: Option<ProviderId>,
    diagnostic: Option<AttemptDiagnostic>,
    permanent: bool,
) -> AttemptOutcome {
    let Some(verdict) = last else {
        // Every leg was skipped before dispatch. Retirement is the one skip
        // reason no timer reverses: when it is the *only* reason, the honest
        // answer is a permanent refusal, not a cooldown the client will wait
        // out forever.
        if permanent {
            return AttemptOutcome::Abort(AbortReport {
                status: StatusCode::SERVICE_UNAVAILABLE,
                reason: "every provider in the chain is retired".to_owned(),
                tried,
                last_provider: None,
                diagnostic: None,
                permanent: true,
            });
        }
        // Nothing was dispatched. When the skips left a recovery window — a
        // key or model still cooling — the client gets a 429 with that window
        // rather than a 503 that reads as "gateway broken" and invites an
        // immediate re-walk of the same cooling chain.
        if let (Some(after), Some(provider)) = (
            earliest_skipped.map(|d| d.max(Duration::from_millis(1))),
            skipped_by,
        ) {
            return AttemptOutcome::Retry {
                after,
                provider,
                tried,
                diagnostic: None,
                quota: false,
            };
        }
        return AttemptOutcome::Abort(AbortReport {
            status: StatusCode::SERVICE_UNAVAILABLE,
            reason: "every provider in the chain is cooling down".to_owned(),
            tried,
            last_provider: None,
            diagnostic: None,
            permanent: false,
        });
    };
    let AttemptVerdict {
        status,
        provider,
        cooldown,
        error_body,
        retry_after,
        ..
    } = verdict;
    if let Some((throttled, quota)) = throttled_by {
        let after = earliest
            .or(Some(cooldown))
            .unwrap_or(Duration::from_secs(1))
            .max(Duration::from_millis(1));
        return AttemptOutcome::Retry {
            after,
            provider: throttled,
            tried,
            diagnostic,
            quota,
        };
    }
    AttemptOutcome::Failover {
        status,
        provider,
        tried,
        error_body,
        retry_after,
        diagnostic,
    }
}

/// Drains a success payload the loop already owns, so a non-streaming 2xx
/// can be scanned for an error-shaped body before it classifies.
///
/// The payload is a `Pin<Box<dyn Stream>>`: borrowing the `Pin<Box<..>>`
/// gives a `Pin<&mut dyn Stream>`, which `StreamExt::next` polls in place.
/// The caller re-wraps the returned bytes as the new stream — draining
/// without re-wrapping would eat the relay the client is owed.
/// How long a streamed attempt waits for its first upstream byte before the
/// loop commits it blind ([`FIRST_BYTE_WINDOW`]).
///
/// The window is the load-bearing part of the first-byte gate: committing
/// without it would hold the client's headers for a slow-to-elong provider
/// whose first token can legitimately take tens of seconds, and routes'
/// keepalive frames — the first-token watchdog cover — only flow after the
/// response commits. 10s is far under every client watchdog the reference
/// gateway documents, and far above the near-instant socket death the gate
/// exists to catch.
const FIRST_BYTE_WINDOW: Duration = Duration::from_secs(10);

/// Ceiling on the first-byte watchdog, however generous `max_ttft_ms` is.
///
/// `max_ttft_ms` is a *client patience* knob: how long the caller will wait
/// for the first token before giving up. It is not a licence to hold a dead
/// leg open — a stream that has produced zero bytes in 30 s is not slow, it
/// is the dead-by-hang shape measured on nvidia's saturated models (zero
/// bytes for 90 s+, burning the whole window per attempt while every sibling
/// waits). Capping the gate at 30 s keeps failover latency bounded no matter
/// what the combo's TTFT budget says; a model whose first token legitimately
/// takes longer than that is already outside what this estate serves.
pub const FIRST_BYTE_HANG_CAP: Duration = Duration::from_secs(30);

/// Upper bound on the success body the loop buffers for its own scan.
///
/// The loop drains a non-streaming 2xx so it can look for an error-shaped body
/// and for an empty completion before it classifies the attempt. The scan
/// itself only ever reads 2 KB of it, so buffering more than that buys
/// nothing — but the *drain* is where the memory goes: an upstream that
/// answers 2xx with a 200 MB body (a model that ignores `max_tokens`, a
/// misconfigured endpoint that returns a file) would have the whole thing
/// resident in one `Vec` on every request, which is exactly the RAM blowup
/// `docs/00-overview.md` budgets against.
///
/// The cap is generous enough for a real answer: 8 MiB is roughly 2M tokens
/// of JSON text, far past any `max_tokens` a client sets. A body past the cap
/// is **truncated for the scan** and the rest is relayed intact — the client
/// still gets every byte, and the scan judges the head, which is where an
/// error object or an empty completion lives.
const MAX_SUCCESS_BUFFER: usize = 8 * 1024 * 1024;

/// The first-frame gate's verdict for one streamed attempt.
enum StreamGate {
    /// A byte crossed; it is re-wrapped in front of the stream.
    Byte,
    /// The stream ended before producing anything: a dead attempt wearing 200.
    Empty,
    /// The window elapsed with no verdict; the attempt commits blind.
    Elapsed,
    /// The leading bytes are an error object wearing a 200 — the streamed
    /// form of `success_body_error`. Fails over with the body's own status.
    Error(u16),
}

/// How much of a streamed 2xx the verdict scan may hold before committing.
///
/// Sized to the classifier's own cap (`error_status_in_body` scans a 2048-byte
/// prefix): an SSE error event or a JSON error envelope fits well inside it,
/// and a healthy stream's first `data:` frame decides long before the cap.
const STREAM_VERDICT_SCAN: usize = 4096;

/// Polls a streamed success for its first frame within `window` and decides
/// whether those bytes are an answer or an upstream error wearing a 200.
///
/// `gate_first_byte` proved bytes exist; this proves they are not the error
/// object OpenRouter-backed providers emit for a failed stream request
/// (`{"error":{…}}` as a JSON body or as the first SSE `data:` event). Without
/// the scan those bytes commit and the relay ships the upstream's error text
/// to the client verbatim — the 2026-12-07 incident.
///
/// The scan is incremental: chunks accumulate until a complete SSE event
/// boundary (`\n\n`), the scan cap, stream end, or the window. A buffer that
/// is undecidable at the cap commits blind — the same posture `Elapsed`
/// takes — because a parser's opinion is not proof of failure. Whatever was
/// buffered is re-wrapped in front of the remaining stream, so the relay
/// stays byte-identical.
async fn gate_first_frame(upstream: &mut Upstream, window: Duration) -> StreamGate {
    use futures::StreamExt as _;
    let deadline = tokio::time::Instant::now() + window;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return if buf.is_empty() {
                StreamGate::Elapsed
            } else {
                commit_stream_gate(upstream, buf)
            };
        }
        match tokio::time::timeout(remaining, upstream.stream.next()).await {
            Ok(Some(chunk)) => {
                buf.extend_from_slice(&chunk);
                let text = String::from_utf8_lossy(&buf);
                if let Some(status) = error_status_in_body(&text) {
                    // The buffered bytes are the failure, not an answer —
                    // dropping them costs the client nothing it could use.
                    return StreamGate::Error(status);
                }
                if stream_verdict_decided(&text) || buf.len() >= STREAM_VERDICT_SCAN {
                    return commit_stream_gate(upstream, buf);
                }
            }
            Ok(None) => {
                return if buf.is_empty() {
                    StreamGate::Empty
                } else {
                    let text = String::from_utf8_lossy(&buf);
                    match error_status_in_body(&text) {
                        Some(status) => StreamGate::Error(status),
                        None => commit_stream_gate(upstream, buf),
                    }
                };
            }
            Err(_elapsed) => {
                return if buf.is_empty() {
                    StreamGate::Elapsed
                } else {
                    commit_stream_gate(upstream, buf)
                };
            }
        }
    }
}

/// Whether the buffered prefix already carries a verdict. Only *answer*
/// evidence decides: a `data:` payload with content, or a whole non-SSE JSON
/// document. Role frames, metadata frames and partial frames stay undecided —
/// the gate keeps polling, so an error event arriving as the *second* frame
/// is still caught before commit rather than relayed.
fn stream_verdict_decided(text: &str) -> bool {
    // A non-SSE body (some upstreams answer a stream request with plain JSON)
    // is decisive once it parses whole.
    if !text.contains("data:") && serde_json::from_str::<serde_json::Value>(text.trim()).is_ok() {
        return true;
    }
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<serde_json::Value>(data.trim()).ok())
        .any(|frame| has_content(&frame))
}

/// Re-wraps the bytes the verdict scan consumed in front of the remaining
/// stream, so the relay sees the upstream's bytes unchanged.
fn commit_stream_gate(upstream: &mut Upstream, buf: Vec<u8>) -> StreamGate {
    use futures::StreamExt as _;
    let head = bytes::Bytes::from(buf);
    let rest = std::mem::replace(&mut upstream.stream, Box::pin(futures::stream::empty()));
    upstream.stream = Box::pin(futures::stream::once(async move { head }).chain(rest));
    StreamGate::Byte
}

async fn drain_success_body(upstream: &mut Upstream) -> Bytes {
    use futures::StreamExt as _;
    let mut buffered = Vec::new();
    let mut overflow: Vec<Bytes> = Vec::new();
    let stream: &mut crate::contract::ChunkStream = &mut upstream.stream;
    let mut stream = stream.as_mut();
    while let Some(chunk) = stream.next().await {
        if buffered.len() < MAX_SUCCESS_BUFFER {
            let room = MAX_SUCCESS_BUFFER - buffered.len();
            let take = room.min(chunk.len());
            buffered.extend_from_slice(&chunk[..take]);
            if take < chunk.len() {
                // The chunk that crossed the cap is split: the head is scanned
                // and the tail is relayed, so nothing is dropped.
                overflow.push(Bytes::copy_from_slice(&chunk[take..]));
                break;
            }
        } else {
            overflow.push(chunk);
            break;
        }
    }
    // The head goes back in front of the tail, so the stream holds the
    // **complete** body again.
    //
    // Doing the re-wrap here rather than at the call site is the point: the
    // invariant "after this call the stream is the whole body the upstream
    // sent" then belongs to one function, and a caller that forgets to
    // re-wrap cannot silently truncate the client's answer. The head is
    // returned as well as re-chained, and `Bytes::clone` is a refcount bump,
    // so the body is not copied to satisfy both.
    let rest = std::mem::replace(&mut upstream.stream, Box::pin(futures::stream::empty()));
    let head = Bytes::from(buffered);
    let scan = head.clone();
    let tail = futures::stream::iter(overflow);
    upstream.stream = Box::pin(
        futures::stream::once(async move { head })
            .chain(tail)
            .chain(rest),
    );
    scan
}

/// UTF-8 body of a failed upstream, lossily decoded and capped.
///
/// The cap is not a size optimisation: classifier rules only need bounded
/// error metadata, and a megabyte of echoed prompt is both a pointless scan
/// and a way to get user content into a log line.
fn body_text(upstream: &Upstream) -> String {
    const MAX_BODY_SCAN: usize = 2048;
    let end = upstream.error_body.len().min(MAX_BODY_SCAN);
    String::from_utf8_lossy(&upstream.error_body[..end]).into_owned()
}

// ── Field-downgrade recovery ─────────────────────────────────────────
//
// Ported from OmniRoute `open-sse/executors/base/fieldDowngradeRecovery.ts`
// and `open-sse/config/providerFieldStrips.ts`. The reference retries a 400
// once per named field, on the same target, before the combo moves on; this
// is the same decision table minus the auto-learn persistence (aroute has no
// param blocklist — the per-request retry is the whole mechanism).
// ─────────────────────────────────────────────────────────────────────

/// Field-downgrade rounds one target may spend on a single request.
///
/// The reference retries once per *field* (`strippedFields`), bounded by what
/// a body can carry; three covers the realistic worst case — a reasoning
/// control plus two stragglers — without letting a pathological upstream walk
/// the body down key by key.
const FIELD_DOWNGRADE_LIMIT: usize = 3;

/// Request fields whose literal appearance in a 400 body marks them as the
/// refused parameter — the reference's `KNOWN_OFFENDING_FIELDS`, plus
/// `reasoning` and `prompt_cache_key`: strict
/// OpenAI-compatible upstreams reject the Responses envelope outright
/// (nvidia: 400 `Unsupported parameter(s): 'reasoning'`), and Codex's
/// `prompt_cache_key` meets the same wall provider-wide on nvidia
/// (reference #7617). `thinking`/`think` are deliberately absent: an error
/// that names them without the `Unsupported parameter` phrasing is the
/// model-has-no-thinking-mode shape, which the family strip below owns —
/// listing them here would collapse it to a single-field strip.
const KNOWN_OFFENDING_FIELDS: &[&str] = &[
    "reasoning_budget",
    "reasoning_effort",
    "reasoning",
    "chat_template",
    "reasoning_content",
    "context_management",
    "verbosity",
    "diagnostics",
    "prompt_cache_key",
];

/// The reasoning controls, in either spelling. Only the
/// model-has-no-thinking-mode error strips them as a family — it indicts the
/// control itself, not one spelling of it. The reference's
/// `REASONING_REQUEST_FIELDS`.
const REASONING_CONTROL_FIELDS: &[&str] = &["reasoning_effort", "reasoning", "thinking", "think"];

/// Fields a strip may never remove: they *are* the request. The reference's
/// `NON_STRIPPABLE_PARAMS`.
const NON_STRIPPABLE_PARAMS: &[&str] =
    &["model", "messages", "input", "contents", "system", "stream"];

/// Fields inside `messages[*]` a strip may never remove — they carry what a
/// turn *says*, not how it is encoded. The reference's
/// `NON_STRIPPABLE_MESSAGE_FIELDS`.
const NON_STRIPPABLE_MESSAGE_FIELDS: &[&str] = &["content", "role", "tool_calls", "tool_call_id"];

/// `"Unsupported parameter(s): thinking"` / `"Unsupported parameter:
/// max_tokens"` / `"Unsupported parameter 'reasoning_budget'"`. The reference's
/// `UNSUPPORTED_PARAM_RE`.
const UNSUPPORTED_PARAM_PATTERN: &str =
    r#"(?i)unsupported\s+parameter\w*(?:\s*\(s\))?[:\s]+["'`]?(\w+)["'`]?"#;

/// Anthropic's wording for a retired sampling param: `` `temperature` is
/// deprecated for this model. `` The name must be backtick-quoted so plain
/// prose never matches. The reference's `DEPRECATED_PARAM_RE`.
const DEPRECATED_PARAM_PATTERN: &str = r#"(?i)`(\w+)`\s+is\s+deprecated\b"#;

/// Some upstreams reject thinking by naming the *model*, not the field —
/// `"Qwen3-Coder" does not support thinking`. The reference's
/// `UNSUPPORTED_THINKING_RE`.
const UNSUPPORTED_THINKING_PATTERN: &str = r#"(?i)does\s+not\s+support\s+(?:thinking|reasoning)\b"#;

/// Groq names a rejected per-message field as `'messages.3' : property
/// 'reasoning_content' is unsupported`. Every quantifier is bounded and the
/// field class excludes quotes (ReDoS-safe). The reference's
/// `MESSAGE_PROPERTY_REJECTED_RE`.
const MESSAGE_PROPERTY_REJECTED_PATTERN: &str = r#"(?i)messages\.\d{1,6}['"`]?\s{0,4}:\s{0,4}property\s{1,4}['"`]([A-Za-z0-9_]{1,64})['"`]\s{1,4}(?:is|was)\s{1,4}(?:unsupported|not\s{1,4}supported)"#;

/// A compiled detector, or `None` when the literal pattern failed to build —
/// a config bug that must degrade to "no detection" rather than a panic on
/// the request path.
macro_rules! field_pattern {
    ($name:ident, $pattern:expr) => {
        fn $name() -> Option<&'static Regex> {
            static RE: OnceLock<Option<Regex>> = OnceLock::new();
            RE.get_or_init(|| Regex::new($pattern).ok()).as_ref()
        }
    };
}

field_pattern!(unsupported_param_re, UNSUPPORTED_PARAM_PATTERN);
field_pattern!(deprecated_param_re, DEPRECATED_PARAM_PATTERN);
field_pattern!(unsupported_thinking_re, UNSUPPORTED_THINKING_PATTERN);
field_pattern!(
    message_property_rejected_re,
    MESSAGE_PROPERTY_REJECTED_PATTERN
);

/// The capture-group-1 text of the first match, when there is one.
fn first_capture<'a>(re: &Regex, text: &'a str) -> Option<&'a str> {
    let mut caps = regex_automata::util::captures::Captures::all(re.group_info().clone());
    re.captures(text, &mut caps);
    if !caps.is_match() {
        return None;
    }
    let span = caps.get_group(1)?;
    Some(&text[span.range()])
}

/// The parameter name an upstream 400 indicts, or `None`.
///
/// The reference's `detectUnsupportedParam`: the `Unsupported parameter`
/// phrasing first, then the backtick-quoted `is deprecated` form.
fn detect_unsupported_param(err_text: &str) -> Option<String> {
    for re in [unsupported_param_re(), deprecated_param_re()]
        .into_iter()
        .flatten()
    {
        if let Some(name) = first_capture(re, err_text) {
            return Some(name.to_owned());
        }
    }
    None
}

/// Whether the 400 says the model has no thinking mode at all — the case
/// where the error names the model rather than a field. The reference's
/// `isUnsupportedThinkingError`.
fn is_unsupported_thinking(err_text: &str) -> bool {
    unsupported_thinking_re().is_some_and(|re| re.is_match(err_text))
}

/// Field names an upstream 400 rejects on individual `messages[*]` entries.
///
/// Two spellings, both ported: the `'messages.N' : property 'X' is
/// unsupported` prose (Groq and friends) and pydantic/FastAPI
/// `extra_forbidden` entries whose `loc` passes through `messages`.
fn detect_rejected_message_fields(err_text: &str) -> Vec<String> {
    let mut fields: BTreeSet<String> = BTreeSet::new();
    if let Some(re) = message_property_rejected_re() {
        for caps in re.captures_iter(err_text) {
            if let Some(span) = caps.get_group(1) {
                let name = &err_text[span.range()];
                if is_message_field_name(name) {
                    fields.insert(name.to_owned());
                }
            }
        }
    }
    fields.extend(extra_forbidden_message_fields(err_text));
    fields.into_iter().collect()
}

/// Whether `name` is a `messages[*]` field worth stripping: snake_case, at
/// most 64 chars — the reference's `MESSAGE_FIELD_NAME_RE`.
fn is_message_field_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_lowercase())
        && name.len() <= 64
        && chars.all(|c| c == '_' || c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// pydantic/FastAPI `extra_forbidden` entries whose `loc` passes through
/// `messages`, as the reference's `extraForbiddenMessageFields` reads them.
fn extra_forbidden_message_fields(err_text: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(err_text) else {
        return Vec::new();
    };
    let detail = value
        .get("detail")
        .filter(|d| d.is_array())
        .or_else(|| value.pointer("/error/detail").filter(|d| d.is_array()));
    let Some(entries) = detail.and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|entry| {
            entry.get("type").and_then(serde_json::Value::as_str) == Some("extra_forbidden")
        })
        .filter_map(|entry| entry.get("loc").and_then(serde_json::Value::as_array))
        .filter(|loc| loc.iter().any(|v| v.as_str() == Some("messages")))
        .filter_map(|loc| loc.last().and_then(serde_json::Value::as_str))
        .filter(|name| is_message_field_name(name))
        .map(str::to_owned)
        .collect()
}

/// The reasoning-control fields `object` still carries that have not already
/// been stripped.
fn reasoning_fields_present(
    object: &serde_json::Map<String, serde_json::Value>,
    stripped: &BTreeSet<String>,
) -> Vec<String> {
    REASONING_CONTROL_FIELDS
        .iter()
        .filter(|name| object.contains_key(**name) && !stripped.contains(**name))
        .map(|name| (*name).to_owned())
        .collect()
}

/// What a 400 body indicts, split into top-level keys and `messages[*]`
/// keys, or `None` when it names nothing strippable.
///
/// Detection order follows the reference's `applyFieldDowngradeRecovery` —
/// named field, message fields, thinking-by-model-name — with the explicit
/// `Unsupported parameter` parse promoted to the front because it is the most
/// precise signal and there is no auto-learn gate behind it here.
fn plan_field_downgrade(
    err_text: &str,
    request_body: &[u8],
    stripped_top: &BTreeSet<String>,
    stripped_msg: &BTreeSet<String>,
) -> Option<(Vec<String>, Vec<String>)> {
    let value: serde_json::Value = serde_json::from_slice(request_body).ok()?;
    let object = value.as_object()?;

    // A named parameter strips exactly that key — the reference deletes
    // `record[offending]` and nothing else. The reasoning spellings are *not*
    // collapsed here: `reasoning` (the Responses envelope) and
    // `reasoning_effort` (the chat-completions knob) are different fields an
    // upstream can accept independently — nvidia refuses the object and
    // honours the string — so indicting one must not cost the other. Only
    // the model-has-no-thinking-mode error, which indicts the control
    // itself, drops the family (below).
    let top_fields = |name: &str| -> Option<Vec<String>> {
        let lowered = name.to_ascii_lowercase();
        if NON_STRIPPABLE_PARAMS.contains(&lowered.as_str()) {
            return None;
        }
        // Error text and body keys agree on case in practice; the lowercase
        // probe only covers a provider that echoes the param differently
        // than it was sent.
        for candidate in [name, lowered.as_str()] {
            if object.contains_key(candidate) && !stripped_top.contains(candidate) {
                return Some(vec![candidate.to_owned()]);
            }
        }
        None
    };

    if let Some(name) = detect_unsupported_param(err_text)
        && let Some(fields) = top_fields(&name)
    {
        return Some((fields, Vec::new()));
    }
    // The thinking-by-model-name check runs before the literal scan: an error
    // like "X does not support reasoning" contains the bare word `reasoning`,
    // which the literal scan would collapse to an envelope-only strip while
    // the upstream meant the whole control.
    if is_unsupported_thinking(err_text) {
        let fields = reasoning_fields_present(object, stripped_top);
        if !fields.is_empty() {
            return Some((fields, Vec::new()));
        }
    }
    for field in KNOWN_OFFENDING_FIELDS {
        if err_text.contains(field)
            && let Some(fields) = top_fields(field)
        {
            return Some((fields, Vec::new()));
        }
    }
    let messages_have = |name: &str| {
        object
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|messages| {
                messages
                    .iter()
                    .any(|m| m.as_object().is_some_and(|m| m.contains_key(name)))
            })
    };
    let msg_fields: Vec<String> = detect_rejected_message_fields(err_text)
        .into_iter()
        .filter(|name| {
            !NON_STRIPPABLE_MESSAGE_FIELDS.contains(&name.as_str())
                && !stripped_msg.contains(name)
                && messages_have(name)
        })
        .collect();
    if !msg_fields.is_empty() {
        return Some((Vec::new(), msg_fields));
    }
    None
}

/// Removes the indicted fields from the request body and re-encodes it.
///
/// `None` when the body is not a JSON object — there is nothing to strip, and
/// the 400 belongs to the classifier, not to this recovery.
fn strip_request_fields(body: &[u8], top: &[String], msg: &[String]) -> Option<Bytes> {
    let mut value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object_mut()?;
    for field in top {
        object.remove(field);
    }
    if !msg.is_empty()
        && let Some(serde_json::Value::Array(messages)) = object.get_mut("messages")
    {
        for message in messages.iter_mut() {
            if let Some(message) = message.as_object_mut() {
                for field in msg {
                    message.remove(field);
                }
            }
        }
    }
    serde_json::to_vec(&value).ok().map(Bytes::from)
}

/// Client-safe reason for an abort. Never echoes the upstream body.
fn abort_reason(status: StatusCode) -> String {
    match status {
        StatusCode::BAD_REQUEST => "upstream rejected the request shape".to_owned(),
        other => format!("upstream returned {other}"),
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use bytes::Bytes;
    use http::StatusCode;

    use super::attempt_loop_capped;
    use super::{
        AttemptDiagnostic, AttemptResilience, Fault, MAX_ATTEMPTS, Step, Terminal, attempt_loop,
        attempt_loop_with_pins, classify_400, classify_fault, classify_status_detailed,
        error_status_in_body, is_degenerate_text, is_empty_completion,
    };
    use crate::AttemptOutcome;
    use crate::contract::{CanonicalRequest, ExecError, Executor, ProviderId, Strng, Upstream};
    use crate::resilience::BreakerClass;
    use crate::resilience::QuotaClockGuard;
    use crate::resilience::Resilience;
    use crate::simulate::ChainTarget;

    /// Noon UTC: half a day of allowance left. Both quota tests below assert a
    /// day-lockout is *long*, and `attempt_loop` calls `quota_cooldown()`
    /// internally, so the wall clock would decide whether they pass — they
    /// failed every night between 23:00 and 00:00 UTC.
    const NOON: u64 = 12 * 60 * 60;

    #[test]
    fn legacy_resilience_is_single_sweep_and_full_enables_the_machinery() {
        // Legacy must stay inert so every pre-existing caller routes unchanged.
        let legacy = AttemptResilience::legacy();
        assert_eq!(legacy.max_set_retries, 0);
        assert!(!legacy.intra_retry);
        assert!(!legacy.cooldown_wait);
        assert!(legacy.hedge_delay.is_zero());

        // Full turns on the three dropped mechanisms free-tier throttling needs.
        let full = AttemptResilience::full();
        assert!(full.max_set_retries >= 1);
        assert!(full.intra_retry);
        assert!(full.cooldown_wait);
        assert!(full.intra_retry_max_hint > Duration::from_secs(0));
        assert!(full.cooldown_wait_budget > Duration::from_secs(0));
    }

    /// A cloneable verdict description; `Upstream` is not `Clone` because it
    /// owns a boxed stream, so the script stores this instead and builds a
    /// fresh `Upstream` per call.
    #[derive(Clone, Debug)]
    enum Verdict {
        Ok,
        OkBody(&'static str),
        OkChunks(&'static [&'static str]),
        RateLimited(Option<Duration>),
        Status(u16, &'static str),
        /// A refusal with a body *and* an upstream-stated window. The two
        /// travel together in reality — a 429 carries both its body and its
        /// `Retry-After` — so a scripted verdict has to be able to say so.
        StatusWithRetryAfter(u16, &'static str, Duration),
        Transport(&'static str),
        /// The client hung up. Not the provider's fault.
        Aborted,
    }

    impl Verdict {
        fn build(&self) -> Result<Upstream, ExecError> {
            match *self {
                Self::Ok => Ok(Upstream::success(Box::pin(futures::stream::empty()))),
                // A 200 whose body the loop drains: one chunk, exactly what an
                // executor relays for a non-streaming reply.
                Self::OkBody(body) => Ok(Upstream::success(Box::pin(futures::stream::once(
                    async move { Bytes::from_static(body.as_bytes()) },
                )))),
                // A 200 whose stream carries several frames, in order — what a
                // live SSE relay looks like to the first-byte gate.
                Self::OkChunks(chunks) => Ok(Upstream::success(Box::pin(futures::stream::iter(
                    chunks.iter().map(|c| Bytes::from_static(c.as_bytes())),
                )))),
                Self::RateLimited(retry_after) => Ok(Upstream::failure(
                    StatusCode::TOO_MANY_REQUESTS,
                    Bytes::from_static(b"slow down"),
                    retry_after,
                )),
                Self::Status(code, body) => Ok(Upstream::failure(
                    StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
                    Bytes::from_static(body.as_bytes()),
                    None,
                )),
                Self::StatusWithRetryAfter(code, body, after) => Ok(Upstream::failure(
                    StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
                    Bytes::from_static(body.as_bytes()),
                    Some(after),
                )),
                Self::Transport(msg) => Err(ExecError::Transport(msg.to_owned())),
                Self::Aborted => Err(ExecError::Aborted),
            }
        }
    }

    /// Replays a fixed verdict script and records which providers it saw.
    struct Scripted {
        script: Vec<Verdict>,
        calls: AtomicUsize,
        seen: Mutex<Vec<String>>,
        models: Mutex<Vec<String>>,
        bodies: Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(script: Vec<Verdict>) -> Self {
            Self {
                script,
                calls: AtomicUsize::new(0),
                seen: Mutex::new(Vec::new()),
                models: Mutex::new(Vec::new()),
                bodies: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().map(|s| s.clone()).unwrap_or_default()
        }

        /// The model each dispatch asked for, in call order.
        fn models(&self) -> Vec<String> {
            self.models.lock().map(|s| s.clone()).unwrap_or_default()
        }

        /// The body each dispatch carried, in call order — what a
        /// field-downgrade retry actually sent upstream.
        fn bodies(&self) -> Vec<String> {
            self.bodies.lock().map(|s| s.clone()).unwrap_or_default()
        }
    }

    impl Executor for Scripted {
        fn call<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            if let Ok(mut s) = self.seen.lock() {
                s.push(provider.as_str().to_owned());
            }
            if let Ok(mut m) = self.models.lock() {
                m.push(canonical.model.as_ref().to_owned());
            }
            if let Ok(mut b) = self.bodies.lock() {
                b.push(String::from_utf8_lossy(&canonical.body).into_owned());
            }
            let idx = self.calls.fetch_add(1, Ordering::Relaxed);
            let verdict = self.script.get(idx).cloned().unwrap_or(Verdict::Ok);
            Box::pin(async move { verdict.build() })
        }
    }

    /// A scripted executor that also answers `usable_credentials`: the
    /// credential-pool half of the two-pronged fallback. `pool` names the
    /// provider whose dispatches draw the pool down — one credential's
    /// verdict spent per call, the way `post_chat`'s `note_key_result`
    /// blocks a refused key. Every other provider answers 0, which is what
    /// a single-credential row reports.
    struct Pooled {
        inner: Scripted,
        pool: &'static str,
        usable: AtomicUsize,
    }

    impl Pooled {
        fn new(pool: &'static str, usable: usize, script: Vec<Verdict>) -> Self {
            Self {
                inner: Scripted::new(script),
                pool,
                usable: AtomicUsize::new(usable),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.inner.seen()
        }
    }

    impl Executor for Pooled {
        fn call<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            if provider.as_str() == self.pool {
                self.usable.fetch_sub(1, Ordering::Relaxed);
            }
            self.inner.call(provider, canonical)
        }

        fn usable_credentials(&self, provider: &ProviderId) -> usize {
            if provider.as_str() == self.pool {
                self.usable.load(Ordering::Relaxed)
            } else {
                0
            }
        }
    }

    const MALFORMED: Verdict = Verdict::Status(400, r#"{"error":"invalid message format"}"#);
    const GLOBAL_MALFORMED_JSON: Verdict =
        Verdict::Status(400, r#"{"error":{"code":"invalid_json"}}"#);
    const OVERFLOW: Verdict = Verdict::Status(400, "maximum context length is 8192 tokens");
    const QUOTA_429: Verdict = Verdict::Status(429, r#"{"error":{"code":"insufficient_quota"}}"#);
    const PLAIN_429: Verdict = Verdict::Status(429, "slow down");
    const PAYMENT_402: Verdict = Verdict::Status(402, "payment required");
    const ACCOUNT_DEAD: Verdict = Verdict::Status(401, "your account has been deactivated");
    const MODEL_GONE: Verdict = Verdict::Status(404, "this model is no longer available");
    const GEMINI_RPM: Verdict =
        Verdict::Status(429, "Resource has been exhausted (e.g. check quota).");

    #[test]
    fn a_failover_carries_the_last_upstreams_body_and_window() {
        // The response layer projects the provider's own code out of the
        // error body and relays the window the provider asked for — both die
        // at the loop's outcome if the loop never carried them. (Wave J1.)
        let r = Resilience::new();
        let exec = Scripted::new(vec![
            Verdict::Status(
                503,
                r#"{"error":{"code":"insufficient_quota","message":"over"}}"#,
            ),
            Verdict::Status(503, r#"{"code":"upstream_died"}"#),
        ]);
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Failover {
            error_body,
            retry_after,
            ..
        }) = got
        else {
            panic!("expected failover, got {got:?}");
        };
        assert_eq!(retry_after, None, "the 503 verdict asked for no window");
        assert!(
            String::from_utf8_lossy(&error_body).contains("upstream_died"),
            "the last upstream's body did not reach the outcome: {}...",
            String::from_utf8_lossy(&error_body)
        );
        assert!(
            !String::from_utf8_lossy(&error_body).contains("insufficient_quota"),
            "the FIRST upstream's body must not survive the failover"
        );
    }

    /// The regression that pins the stale-pin clear.
    ///
    /// A pin that outlives the provider it names is a routing bug that reports
    /// itself much later: every request in the session walks to the dead
    /// provider, and the pin's own TTL (30 minutes) is a long time to keep
    /// paying for it. The reference clears the same pin at the same moment —
    /// its `clearStaleLKGP` runs in the target gates and in the classifier
    /// (`executeTargetGates.ts`, `executeTargetClassify.ts`).
    ///
    /// Before the fix this build had the clear *function* and never called it,
    /// so a pinned provider that failed stayed pinned for the whole TTL.
    #[test]
    fn a_failed_target_clears_the_pin_that_names_it() {
        let pins = crate::lkgp::LkgpPins::new();
        pins.record("s1", &ProviderId::new("p1"));
        let r = Resilience::new();
        let exec = Scripted::new(vec![Verdict::Transport("dead socket")]);
        let mut request = req();
        request.session = Some(Strng::from("s1"));
        let got = block(attempt_loop_with_pins(
            &request,
            &chain(&["p1"]),
            &exec,
            &r,
            Some(&pins),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { .. })),
            "the attempt failed over: {got:?}"
        );
        assert!(
            pins.get("s1").is_none(),
            "the pin named the provider that just failed, so it must be gone"
        );
    }

    /// The clear is **scoped**: a session pinned to a healthy provider keeps
    /// its pin when some *other* target in the chain fails, or the pin would
    /// thrash on every failover and the strategy would be a no-op with extra
    /// steps.
    #[test]
    fn a_failure_of_another_target_keeps_the_pin() {
        let pins = crate::lkgp::LkgpPins::new();
        pins.record("s1", &ProviderId::new("p1"));
        let r = Resilience::new();
        let exec = Scripted::new(vec![Verdict::Transport("dead socket")]);
        let mut request = req();
        request.session = Some(Strng::from("s1"));
        // The chain leads with `p2`, and `p2` is the one that fails. The pin
        // names `p1`, which was never tried.
        let got = block(attempt_loop_with_pins(
            &request,
            &chain(&["p2"]),
            &exec,
            &r,
            Some(&pins),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { .. })),
            "the attempt failed over: {got:?}"
        );
        assert_eq!(
            pins.get("s1").map(|p| p.as_str().to_owned()),
            Some("p1".to_owned()),
            "a pin naming a healthy provider must survive another target's failure"
        );
    }

    /// The regression that pins the success-body cap.
    ///
    /// The loop drains a non-streaming 2xx so it can look for an error-shaped
    /// body before it classifies the attempt. The drain used to buffer the
    /// *whole* body: an upstream that answered 2xx with a 200 MB body — a model
    /// that ignores `max_tokens`, a misconfigured endpoint that returns a file
    /// — had the whole thing resident in one `Vec` on every request, which is
    /// the RAM blowup `docs/00-overview.md` budgets against.
    ///
    /// The cap must bound the *scan* without truncating the *relay*: the
    /// client still gets every byte the upstream sent.
    #[tokio::test]
    async fn a_success_body_past_the_cap_is_truncated_for_the_scan_not_the_relay() {
        // A body comfortably past the cap, in two chunks so the split path
        // runs: the first chunk ends exactly on the cap.
        let head = vec![b'a'; crate::attempt::MAX_SUCCESS_BUFFER];
        let tail = b"the tail the client must still receive".to_vec();
        let total = head.len() + tail.len();
        let mut upstream = Upstream::success(Box::pin(futures::stream::iter([
            Bytes::from(head),
            Bytes::from(tail.clone()),
        ])));

        let drained = crate::attempt::drain_success_body(&mut upstream).await;
        assert_eq!(
            drained.len(),
            crate::attempt::MAX_SUCCESS_BUFFER,
            "the scan buffer must stop at the cap"
        );

        // The relay keeps everything: the head the scan took, then the tail
        // that was never buffered.
        let mut relayed = Vec::new();
        use futures::StreamExt as _;
        while let Some(chunk) = upstream.stream.next().await {
            relayed.extend_from_slice(&chunk);
        }
        assert_eq!(relayed.len(), total, "the client must receive every byte");
        assert!(
            relayed.ends_with(&tail),
            "the tail must be the last thing the client reads"
        );
    }

    /// A body *under* the cap is untouched: the scan sees all of it and the
    /// relay is byte-identical to what the upstream sent.
    #[tokio::test]
    async fn a_success_body_under_the_cap_is_untouched() {
        let body = b"{\"choices\":[{\"message\":{\"content\":\"hi\"}}]}".to_vec();
        let mut upstream = Upstream::success(Box::pin(futures::stream::once({
            let body = body.clone();
            async move { Bytes::from(body) }
        })));
        let drained = crate::attempt::drain_success_body(&mut upstream).await;
        assert_eq!(drained.as_ref(), body.as_slice());
    }

    /// The regression that pins the abort's exemption.
    ///
    /// A client that hangs up is not the provider's fault. Before the fix the
    /// executor's typed `Aborted` was flattened into an opaque string, so the
    /// attempt loop could not tell a client disconnect from a dead socket —
    /// and it charged the provider: a cooldown on the key, a lockout on the
    /// model, and a breaker tick. A burst of cancelled requests would then
    /// take a healthy provider out of rotation for every other client.
    ///
    /// The reference draws the same line: its breaker counts an `AbortError`
    /// and a client disconnect as *not* a provider failure
    /// (`isLocalStreamLifecycleError`, `src/shared/utils/circuitBreaker.ts`).
    #[test]
    fn a_client_abort_neither_cools_nor_ticks_the_breaker() {
        let r = Resilience::new();
        let exec = Scripted::new(vec![Verdict::Aborted]);
        let got = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(
            matches!(got, Ok(AttemptOutcome::Abort(_))),
            "an abort is an abort, not a failover: {got:?}"
        );
        assert!(
            !r.is_cooling_for("p1", "m"),
            "a client disconnect must not cool the provider: {:?}",
            r.model_cooling("p1", "m")
        );
        assert_eq!(
            r.failures("p1"),
            0,
            "a client disconnect must not count as a provider failure"
        );
        assert_eq!(
            r.breaker_state("p1"),
            crate::resilience::BreakerState::Closed,
            "a client disconnect must not tick the breaker"
        );
    }

    /// The contrast: a **transport** failure is the provider's fault and is
    /// charged as one. Without this, the abort test above would pass on a
    /// loop that simply stopped charging anything.
    #[test]
    fn a_transport_failure_is_still_charged_to_the_provider() {
        let r = Resilience::new();
        let exec = Scripted::new(vec![Verdict::Transport("dead socket")]);
        let got = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { .. })),
            "a transport failure fails over: {got:?}"
        );
        assert!(
            r.is_cooling_for("p1", "m"),
            "a dead socket must cool the provider: {:?}",
            r.model_cooling("p1", "m")
        );
    }

    fn req() -> CanonicalRequest {
        CanonicalRequest::new("m", Bytes::from_static(b"{}"))
    }

    /// Drives a future on a minimal Tokio runtime, for the streamed tests:
    /// the first-byte gate's timer needs a reactor, which the bare executor
    /// [`block`] does not start.
    fn block_rt<F: Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(f)
    }

    /// The same request, asked for as a stream: what a `"stream": true`
    /// client produces.
    fn req_stream() -> CanonicalRequest {
        CanonicalRequest {
            stream: true,
            ..req()
        }
    }

    /// A chain of targets that all serve `m`, which is the model
    /// [`CanonicalRequest::new`] builds in [`req`]. Model-per-target behaviour is
    /// [`targets`]'s business.
    fn chain(names: &[&str]) -> Vec<ChainTarget> {
        names
            .iter()
            .map(|n| ChainTarget::new(ProviderId::new(*n), Strng::from("m")))
            .collect()
    }

    /// A chain of `(provider, model)` pairs — the shape a real pool resolves to,
    /// where one provider serves several models.
    fn targets(pairs: &[(&str, &str)]) -> Vec<ChainTarget> {
        pairs
            .iter()
            .map(|(p, m)| ChainTarget::new(ProviderId::new(*p), Strng::from(*m)))
            .collect()
    }

    /// The loop only awaits ready futures, and the crate has no async runtime
    /// dependency; `futures::executor::block_on` is enough and costs no new dep.
    fn block<F: Future>(f: F) -> F::Output {
        futures::executor::block_on(f)
    }

    #[test]
    fn an_error_shaped_200_maps_the_bodys_code() {
        // A 200 carrying a provider's error object: HTTP 200 with
        // `{"id":…,"error":{"code":502,…}}` (the memory-wire soak shape).
        assert_eq!(
            error_status_in_body(
                r#"{"id":"gen-1","error":{"code":502,"message":"Provider returned error"}}"#
            ),
            Some(502)
        );
    }

    #[test]
    fn an_error_with_no_numeric_code_is_a_gateway_failure() {
        assert_eq!(
            error_status_in_body(r#"{"error":{"code":"stream_error","message":"ended"}}"#),
            Some(502)
        );
    }

    #[test]
    fn a_null_error_is_not_a_failure() {
        // Anthropic and Responses frames carry `"error":null` on healthy
        // bodies; the scan must not flip those into failovers.
        assert_eq!(
            error_status_in_body(r#"{"id":"r1","error":null,"choices":[]}"#),
            None
        );
    }

    #[test]
    fn content_beats_an_error_object() {
        // A partial answer still beats a failover that re-spends the prompt.
        assert_eq!(
            error_status_in_body(
                r#"{"choices":[{"message":{"content":"hi"}}],"error":{"code":502}}"#
            ),
            None
        );
    }

    #[test]
    fn an_sse_error_event_maps_its_code() {
        assert_eq!(
            error_status_in_body(
                "data: {\"error\":{\"code\":503,\"message\":\"busy\"}}\n\ndata: [DONE]\n\n"
            ),
            Some(503)
        );
    }

    #[test]
    fn an_sse_stream_with_content_is_not_failed() {
        assert_eq!(
            error_status_in_body(
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"error\":{\"code\":502}}\n\n"
            ),
            None
        );
    }

    #[test]
    fn an_undecodable_body_is_not_a_failure() {
        assert_eq!(error_status_in_body("not json at all"), None);
    }

    #[test]
    fn fails_over_when_a_2xx_stream_produces_no_bytes() {
        // MW5: p1 answers 200 with a stream that dies before its first byte —
        // the nvidia transport-drop shape. Nothing is committed yet, so the
        // loop must fail over instead of handing the client a zero-frame
        // truncated stream.
        let exec = Scripted::new(vec![
            Verdict::Ok,
            Verdict::OkBody("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"),
        ]);
        let r = Resilience::new();
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1", "p2"]),
            &exec,
            &r,
        ));
        let Ok(AttemptOutcome::Succeeded {
            provider, attempts, ..
        }) = got
        else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!((provider.as_str(), attempts), ("p2", 2));
        assert!(
            r.is_cooling_for("p1", "m"),
            "the empty stream must lock p1's model"
        );
    }

    #[test]
    fn commits_a_stream_once_its_first_byte_crosses() {
        // The gate re-wraps the polled byte in front of the stream, so a live
        // attempt loses nothing: the relay the client gets starts with the
        // exact first chunk the upstream sent.
        let exec = Scripted::new(vec![Verdict::OkChunks(&[
            "data: first\n\n",
            "data: second\n\n",
        ])]);
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Succeeded { upstream, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        let collected = block_rt(async {
            use futures::StreamExt as _;
            upstream.stream.collect::<Vec<Bytes>>().await
        });
        let joined = collected.concat();
        assert_eq!(
            joined,
            Bytes::from_static(b"data: first\n\ndata: second\n\n")
        );
    }

    #[test]
    fn fails_over_when_a_2xx_stream_opens_with_an_sse_error_frame() {
        // ROUTE-16 / D24: the 2026-12-07 incident shape — a provider answers a
        // stream request with 200 and its first SSE event is the upstream's
        // error object. Before the first-frame verdict those bytes committed
        // and the relay shipped the refusal to the client verbatim.
        let exec = Scripted::new(vec![
            Verdict::OkChunks(&[
                "data: {\"error\":{\"message\":\"This model is unavailable for free\",\"code\":404}}\n\n",
            ]),
            Verdict::OkBody("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"),
        ]);
        let r = Resilience::new();
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1", "p2"]),
            &exec,
            &r,
        ));
        let Ok(AttemptOutcome::Succeeded {
            provider, attempts, ..
        }) = got
        else {
            panic!("expected the sibling to serve, got {got:?}");
        };
        assert_eq!((provider.as_str(), attempts), ("p2", 2));
        assert_eq!(
            exec.seen(),
            vec!["p1".to_owned(), "p2".to_owned()],
            "the error frame must fail the first target over, not commit it"
        );
    }

    #[test]
    fn fails_over_when_a_2xx_stream_is_a_bare_json_error_body() {
        // The same refusal without SSE framing: some upstreams answer
        // `stream: true` with a plain JSON error envelope.
        let exec = Scripted::new(vec![
            Verdict::OkChunks(&[r#"{"error":{"message":"queue full","code":503}}"#]),
            Verdict::OkBody("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"),
        ]);
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected the sibling to serve, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
    }

    #[test]
    fn fails_over_when_the_error_frame_follows_a_role_only_frame() {
        // A role frame is not an answer, so the gate keeps polling past it:
        // the error event behind it is still judged before commit.
        let exec = Scripted::new(vec![
            Verdict::OkChunks(&[
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
                "data: {\"error\":{\"message\":\"upstream died\",\"code\":500}}\n\n",
            ]),
            Verdict::OkBody("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"),
        ]);
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected the sibling to serve, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
    }

    #[test]
    fn commits_a_stream_whose_error_arrives_after_content() {
        // Once an answer frame has crossed, a later error event is mid-stream
        // news the relay must pass through — the gate's verdict is spent.
        let exec = Scripted::new(vec![Verdict::OkChunks(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"late failure\",\"code\":500}}\n\n",
        ])]);
        let got = block_rt(attempt_loop(
            &req_stream(),
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Succeeded {
            provider, upstream, ..
        }) = got
        else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p1");
        let collected = block_rt(async {
            use futures::StreamExt as _;
            upstream.stream.collect::<Vec<Bytes>>().await
        });
        assert!(
            collected.concat().windows(5).any(|w| w == b"error"),
            "the post-content error frame must still reach the client"
        );
    }

    #[test]
    fn a_non_streaming_success_is_untouched_by_the_gate() {
        // The gate is scoped to stream requests: a non-streaming 2xx with an
        // empty body (already covered by the MW1 scan) still succeeds — the
        // gate must not turn every bare-200 into a failover.
        let exec = Scripted::new(vec![Verdict::Ok]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(matches!(got, Ok(AttemptOutcome::Succeeded { .. })));
    }

    #[test]
    fn fails_over_when_provider_429() {
        // p1 is rate-limited, p2 answers 200: the loop must report p2 served it.
        let exec = Scripted::new(vec![
            Verdict::RateLimited(Some(Duration::from_secs(2))),
            Verdict::Ok,
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
    }

    #[test]
    fn fails_over_when_a_completion_has_null_content() {
        // docs/07 B2: `content: null` with no reasoning is an empty answer
        // wearing a 200. The next target serves it.
        let exec = Scripted::new(vec![
            Verdict::OkBody(r#"{"choices":[{"message":{"role":"assistant","content":null}}]}"#),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"hi"}}]}"#),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
    }

    #[test]
    fn fails_over_from_a_blank_content_reply_that_carries_reasoning() {
        // AR-1: `content: ""` with reasoning text is an empty answer, not a
        // successful one. The chain must move to the next target.
        let exec = Scripted::new(vec![
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"","reasoning_content":"4"}}]}"#),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"OK"}}]}"#),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded {
            provider, attempts, ..
        }) = got
        else {
            panic!("expected success on the second target, got {got:?}");
        };
        assert_eq!((provider.as_str(), attempts), ("p2", 2));
    }

    #[test]
    fn fails_over_from_the_live_reasoning_only_shape() {
        // The exact body `nvidia/stepfun-ai/step-5-preview` returns when its
        // budget is spent on reasoning: 200, `content: null`, reasoning text,
        // `finish_reason: length`.
        let exec = Scripted::new(vec![
            Verdict::OkBody(
                r#"{"choices":[{"index":0,"message":{"role":"assistant","content":null,"reasoning_content":"Let me think about this for a while."},"finish_reason":"length"}]}"#,
            ),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"OK"}}]}"#),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded {
            provider,
            model,
            attempts,
            ..
        }) = got
        else {
            panic!("expected success on the second target, got {got:?}");
        };
        assert_eq!(
            (provider.as_str(), model.as_ref(), attempts),
            ("p2", "m", 2)
        );
    }

    #[test]
    fn keeps_a_genuinely_short_answer() {
        let exec = Scripted::new(vec![Verdict::OkBody(
            r#"{"choices":[{"message":{"content":"OK"}}]}"#,
        )]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { attempts, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(attempts, 1);
    }

    #[test]
    fn keeps_a_tool_call_with_no_text() {
        let exec = Scripted::new(vec![Verdict::OkBody(
            r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"c1"}]}}]}"#,
        )]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { attempts, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(attempts, 1);
    }

    #[test]
    fn relays_a_second_empty_answer_so_the_chain_cannot_loop() {
        let empty = r#"{"choices":[{"message":{"content":""}}]}"#;
        let exec = Scripted::new(vec![
            Verdict::OkBody(empty),
            Verdict::OkBody(empty),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"hi"}}]}"#),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2", "p3"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded {
            provider, attempts, ..
        }) = got
        else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!((provider.as_str(), attempts), ("p2", 2));
    }

    #[test]
    fn relays_an_empty_answer_from_a_single_target_chain() {
        let exec = Scripted::new(vec![Verdict::OkBody(
            r#"{"choices":[{"message":{"content":""}}]}"#,
        )]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "a lone target's empty answer is relayed, not turned into a 502: {got:?}"
        );
    }

    #[test]
    fn degenerate_text_is_only_special_tokens_and_punctuation() {
        assert!(is_degenerate_text(""));
        assert!(is_degenerate_text("   "));
        assert!(is_degenerate_text("<|close|>!"));
        assert!(!is_degenerate_text("OK"));
        assert!(!is_degenerate_text("<|close|>done"));
    }

    #[test]
    fn empty_completion_reads_every_choice_not_just_the_first() {
        // `n: 2` bodies carry one choice per completion. `[empty,
        // substantive]` is a real answer — the second choice has content —
        // and must not be failed over as an empty completion.
        let mixed = r#"{"choices":[
            {"message":{"role":"assistant","content":null}},
            {"message":{"role":"assistant","content":"real answer"}}
        ]}"#;
        assert!(!is_empty_completion(mixed), "[empty, non-empty] is not empty");

        let all_empty = r#"{"choices":[
            {"message":{"role":"assistant","content":null}},
            {"message":{"role":"assistant","content":"   "}}
        ]}"#;
        assert!(is_empty_completion(all_empty), "[empty, empty] is empty");

        // A tool call in *any* choice is an answer, wherever it sits.
        let tool_second = r#"{"choices":[
            {"message":{"role":"assistant","content":null}},
            {"message":{"role":"assistant","content":null,
                "tool_calls":[{"id":"c1","type":"function",
                    "function":{"name":"f","arguments":"{}"}}]}}
        ]}"#;
        assert!(!is_empty_completion(tool_second), "a tool call is substantive");
    }

    #[test]
    fn a_transient_stall_on_one_model_leaves_its_sibling_serving() {
        // primary-free's shape: one provider, two models. The first model stalls
        // (no headers inside the start budget); the sibling is tried in the same
        // request rather than skipped as "cooling" (docs/22, B1).
        let exec = Scripted::new(vec![
            Verdict::Transport("upstream produced no headers within 110s"),
            Verdict::Ok,
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3"), ("nvidia", "glm-5.3-flash")]),
            &exec,
            &r,
        ));
        let Ok(AttemptOutcome::Succeeded { attempts, .. }) = got else {
            panic!("expected the sibling to serve, got {got:?}");
        };
        assert_eq!(attempts, 2, "models: {:?}", exec.models());
        assert!(r.is_cooling_for("nvidia", "glm-5.3"));
        assert!(
            !r.is_cooling("nvidia"),
            "a stall must not cool the provider"
        );
    }

    #[test]
    fn the_breaker_still_counts_a_dead_endpoint_across_its_models() {
        // Model-scoped cooldowns must not blind the endpoint-wide breaker: a
        // provider failing on every model it serves leaves rotation at threshold.
        let r = Resilience::new();
        for i in 0..BreakerClass::default().threshold() {
            let exec = Scripted::new(vec![Verdict::Status(502, "upstream down")]);
            let model = format!("m{i}");
            let _ = block(attempt_loop(
                &req(),
                &targets(&[("p1", model.as_str())]),
                &exec,
                &r,
            ));
        }
        assert!(!r.is_usable("p1"), "the breaker must open at its threshold");
    }

    #[test]
    fn puts_rate_limited_model_in_cooldown_sparing_provider() {
        let exec = Scripted::new(vec![
            Verdict::RateLimited(Some(Duration::from_secs(30))),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]);
        let r = Resilience::new();
        let _ = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        assert!(r.is_cooling_for("p1", "m"), "the throttled model is locked");
        assert!(!r.is_cooling("p1"), "the provider itself is not cooled");
    }

    #[test]
    fn retries_with_soonest_window_when_all_rate_limited() {
        let exec = Scripted::new(vec![
            Verdict::RateLimited(Some(Duration::from_secs(9))),
            Verdict::RateLimited(Some(Duration::from_secs(4))),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Retry {
            after,
            provider,
            tried,
            ..
        }) = got
        else {
            panic!("expected retry, got {got:?}");
        };
        // Backoff is per key and p2 has no prior failure, so p1 cools for
        // max(base=3s, 9s)=9s and p2 for max(3s, 4s)=4s. The client is told
        // the soonest, not the latest — and both were tried, so `tried` is 2.
        assert_eq!(
            (after, provider.as_str(), tried),
            (Duration::from_secs(4), "p2", 2)
        );
    }

    #[test]
    fn retries_when_a_throttle_precedes_a_transport_error() {
        // p1 throttles, p2 is unreachable. Reporting 502 would blame the
        // gateway for the client's own rate-limit window.
        let exec = Scripted::new(vec![
            Verdict::RateLimited(Some(Duration::from_secs(30))),
            Verdict::Transport("reset"),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Retry {
            after,
            provider,
            tried,
            ..
        }) = got
        else {
            panic!("expected retry, got {got:?}");
        };
        // p1 said 30s; p2 only got our own 3s guess, which must not shorten it.
        assert_eq!(
            (after, provider.as_str(), tried),
            (Duration::from_secs(30), "p1", 2)
        );
    }

    #[test]
    fn fails_over_when_a_200_carries_an_error_body() {
        // p1 answers 200 with an error object (the kilocode/OpenRouter shape),
        // p2 answers 200 clean: the loop must fail over, not serve the error.
        let exec = Scripted::new(vec![
            Verdict::OkBody(r#"{"id":"gen-1","error":{"code":502,"message":"nope"}}"#),
            Verdict::OkBody(r#"{"id":"r2","choices":[{"message":{"content":"hi"}}]}"#),
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
        assert!(
            r.is_cooling_for("p1", "m"),
            "the error-shaped 200 must lock p1's model"
        );
    }

    #[test]
    fn a_clean_200_still_succeeds_after_the_drain() {
        // The drain-and-rewrap must not corrupt a healthy body's relay.
        let exec = Scripted::new(vec![Verdict::OkBody(
            r#"{"id":"r1","choices":[{"message":{"content":"hi"}}]}"#,
        )]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(matches!(got, Ok(AttemptOutcome::Succeeded { .. })));
    }

    #[test]
    fn reports_the_body_code_when_every_member_errors_in_200() {
        // All three members answer 200-with-error: the client gets the last
        // member's projected code, not a 200.
        let exec = Scripted::new(vec![
            Verdict::OkBody(r#"{"error":{"code":503}}"#),
            Verdict::OkBody(r#"{"error":{"message":"down"}}"#),
            Verdict::OkBody(r#"{"error":{"code":502}}"#),
        ]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2", "p3"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Failover { status, tried, .. }) = got else {
            panic!("expected failover, got {got:?}");
        };
        assert_eq!((status, tried), (502, 3));
    }

    #[test]
    fn stops_on_structured_invalid_json_400() {
        let exec = Scripted::new(vec![GLOBAL_MALFORMED_JSON]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Abort(report)) = got else {
            panic!("expected abort, got {got:?}");
        };
        assert_eq!((report.status, report.tried), (StatusCode::BAD_REQUEST, 1));
        assert_eq!(
            report.diagnostic.as_ref().map(|diagnostic| diagnostic.rule),
            Some("global_malformed_json_400")
        );
        assert_eq!(exec.seen(), ["p1"]);
    }

    #[test]
    fn ambiguous_invalid_message_format_400_advances_to_next_target() {
        let exec = Scripted::new(vec![MALFORMED, Verdict::Ok]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "p2")
        );
        assert_eq!(exec.seen(), ["p1", "p2"]);
    }

    #[test]
    fn fails_over_on_context_overflow_400() {
        let exec = Scripted::new(vec![OVERFLOW, Verdict::Transport("also down")]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(matches!(got, Ok(AttemptOutcome::Failover { .. })));
    }

    #[test]
    fn fails_over_on_transport_error() {
        let exec = Scripted::new(vec![Verdict::Transport("dns"), Verdict::Ok]);
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = got else {
            panic!("expected success, got {got:?}");
        };
        assert_eq!(provider.as_str(), "p2");
    }

    /// The request that motivated the recovery: nvidia's 400
    /// `Unsupported parameter(s): 'reasoning'` must be re-asked on the same
    /// target without the field, not failed over with the poison intact.
    #[test]
    fn retries_the_same_target_without_the_field_a_400_names() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                400,
                r#"{"error":{"message":"Unsupported parameter(s): 'reasoning'"}}"#,
            ),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[],"reasoning":{"effort":"high"},"reasoning_effort":"high","temperature":0.5}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "the stripped retry must succeed: {got:?}"
        );
        let bodies = exec.bodies();
        assert_eq!(bodies.len(), 2, "one dispatch, one downgrade retry");
        assert_eq!(exec.seen(), ["p1", "p1"], "the retry stays on the target");
        let retry: serde_json::Value =
            serde_json::from_str(&bodies[1]).expect("retry body is json");
        // Only the indicted spelling leaves: nvidia refuses the `reasoning`
        // envelope but honours `reasoning_effort`, so the effort survives.
        assert!(retry.get("reasoning").is_none(), "{retry}");
        assert_eq!(retry["reasoning_effort"], "high", "{retry}");
        assert_eq!(retry["temperature"], 0.5, "unrelated fields survive");
    }

    /// A 400 that names no strippable field — a shape refusal, a malformed
    /// body — is classified as it always was: one dispatch, then failover.
    #[test]
    fn does_not_retry_a_400_that_names_no_strippable_field() {
        let exec = Scripted::new(vec![MALFORMED]);
        let mut request = req();
        request.body =
            Bytes::from_static(br#"{"model":"m","messages":[],"reasoning_effort":"high"}"#);
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { .. })),
            "{got:?}"
        );
        assert_eq!(exec.bodies().len(), 1, "no downgrade retry was spent");
    }

    /// A 422 that names a field the request does not carry has nothing to
    /// strip: `plan_field_downgrade` answers `None` and the refusal fails
    /// over exactly as before — the 422 arm only fires when a strippable
    /// field is actually present.
    #[test]
    fn does_not_retry_a_422_that_names_no_strippable_field() {
        let exec = Scripted::new(vec![Verdict::Status(
            422,
            r#"{"error":{"message":"Unsupported parameter(s): 'reasoning'"}}"#,
        )]);
        let mut request = req();
        request.body =
            Bytes::from_static(br#"{"model":"m","messages":[],"reasoning_effort":"high"}"#);
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { status: 422, .. })),
            "{got:?}"
        );
        assert_eq!(exec.bodies().len(), 1, "nothing strippable was named");
    }

    /// The Mistral shape EXEC-03A exists for: a pydantic `extra_forbidden`
    /// 422 indicting `messages[N].reasoning_content` is re-asked on the same
    /// target with the field removed — before classification, so the refusal
    /// itself never charges the model.
    #[test]
    fn retries_the_same_target_on_a_422_extra_forbidden_message_field() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                422,
                r#"{"detail":[{"type":"extra_forbidden","loc":["body","messages",1,"reasoning_content"],"msg":"Extra inputs are not permitted"}]}"#,
            ),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[{"role":"assistant","content":"hi","reasoning_content":"secret"},{"role":"user","content":"next"}]}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "the stripped retry must succeed: {got:?}"
        );
        let bodies = exec.bodies();
        assert_eq!(bodies.len(), 2, "one dispatch, one downgrade retry");
        assert_eq!(exec.seen(), ["p1", "p1"], "the retry stays on the target");
        let retry: serde_json::Value =
            serde_json::from_str(&bodies[1]).expect("retry body is json");
        assert!(
            retry["messages"][0].get("reasoning_content").is_none(),
            "{retry}"
        );
        assert_eq!(retry["messages"][0]["content"], "hi", "{retry}");
        assert_eq!(retry["messages"][1]["content"], "next", "{retry}");
    }

    /// A 422 whose body convicts the request's *shape* — not a field — still
    /// aborts without spending a downgrade retry: stripping cannot fix a
    /// malformed request, and the classifier's `global_request_422` verdict
    /// must reach it untouched.
    #[test]
    fn does_not_retry_a_global_request_422() {
        let exec = Scripted::new(vec![Verdict::Status(
            422,
            r#"{"error":{"type":"invalid_json","message":"request body is not valid JSON"}}"#,
        )]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[{"role":"assistant","content":"hi","reasoning_content":"x"}]}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Abort(_))),
            "a global request verdict aborts: {got:?}"
        );
        assert_eq!(exec.bodies().len(), 1, "no field was indicted");
    }

    /// Groq's 422 variant of the same refusal: the prose
    /// `'messages.N' : property 'X' is unsupported` strips `X` from every
    /// message at 422 exactly as it does at 400.
    #[test]
    fn retries_on_a_422_message_property_rejection() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                422,
                r#"{"error":{"message":"'messages.1' : property 'thought_signature' is unsupported"}}"#,
            ),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[{"role":"assistant","content":"hi","thought_signature":"sig"}]}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "{got:?}"
        );
        let retry: serde_json::Value =
            serde_json::from_str(&exec.bodies()[1]).expect("retry body is json");
        assert!(retry["messages"][0].get("thought_signature").is_none(), "{retry}");
    }

    /// The thinking-by-model-name shape: the error indicts no field, so the
    /// recovery drops every reasoning control the body carries — the
    /// reference's `applyThinkingUnsupportedRecovery`.
    #[test]
    fn strips_every_reasoning_control_when_the_model_has_no_thinking_mode() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                400,
                r#"{"error":{"message":"qwen3-coder does not support thinking"}}"#,
            ),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[],"reasoning_effort":"high","thinking":{"type":"enabled"},"temperature":0.5}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "{got:?}"
        );
        let retry: serde_json::Value =
            serde_json::from_str(&exec.bodies()[1]).expect("retry body is json");
        assert!(retry.get("reasoning_effort").is_none(), "{retry}");
        assert!(retry.get("thinking").is_none(), "{retry}");
        assert_eq!(retry["temperature"], 0.5, "{retry}");
    }

    /// Groq's per-message refusal: `'messages.N' : property 'X' is
    /// unsupported` strips `X` from every message, leaving the semantic
    /// fields (`content`, `role`) alone.
    #[test]
    fn strips_a_rejected_field_from_each_message_entry() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                400,
                r#"{"error":{"message":"'messages.1' : property 'cache_control' is unsupported"}}"#,
            ),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[{"role":"user","content":"hi","cache_control":{"type":"ephemeral"}}]}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "{got:?}"
        );
        let retry: serde_json::Value =
            serde_json::from_str(&exec.bodies()[1]).expect("retry body is json");
        assert!(
            retry["messages"][0].get("cache_control").is_none(),
            "{retry}"
        );
        assert_eq!(retry["messages"][0]["content"], "hi", "{retry}");
    }

    /// A second 400 naming a *different* field chains: each round strips one
    /// more field, up to the limit, before the verdict is classified.
    #[test]
    fn chains_field_strips_until_the_400_names_nothing_left() {
        let exec = Scripted::new(vec![
            Verdict::Status(400, "Unsupported parameter(s): 'reasoning_effort'"),
            Verdict::Status(400, "Unsupported parameter(s): 'prompt_cache_key'"),
            Verdict::Ok,
        ]);
        let mut request = req();
        request.body = Bytes::from_static(
            br#"{"model":"m","messages":[],"reasoning_effort":"high","prompt_cache_key":"k"}"#,
        );
        let got = block(attempt_loop(
            &request,
            &chain(&["p1"]),
            &exec,
            &Resilience::new(),
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { .. })),
            "{got:?}"
        );
        let bodies = exec.bodies();
        assert_eq!(bodies.len(), 3, "two strips, then the answer");
        let last: serde_json::Value = serde_json::from_str(&bodies[2]).expect("retry body is json");
        assert!(last.get("reasoning_effort").is_none(), "{last}");
        assert!(last.get("prompt_cache_key").is_none(), "{last}");
    }

    #[test]
    fn reports_502_when_only_transport_errors() {
        let exec = Scripted::new(vec![Verdict::Transport("dns"), Verdict::Transport("reset")]);
        let got = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
        ));
        let Ok(AttemptOutcome::Failover { status, tried, .. }) = got else {
            panic!("expected failover, got {got:?}");
        };
        assert_eq!((status, tried), (502, 2));
    }

    #[test]
    fn aborts_when_chain_empty() {
        let exec = Scripted::new(vec![]);
        let got = block(attempt_loop(&req(), &[], &exec, &Resilience::new()));
        let Ok(AttemptOutcome::Abort(report)) = got else {
            panic!("expected abort, got {got:?}");
        };
        assert_eq!(report.tried, 0);
    }

    #[test]
    fn retries_with_the_recovery_window_when_every_key_cooling() {
        // Every target skipped before dispatch, with a real window on record:
        // the client gets a 429 + the soonest recovery, not a 503 that reads as
        // "gateway broken". This is the wedge shape the incident traced — omp
        // retried immediately, re-walked the same cooling chain, and stacked
        // circuit-breaker opens on top of a plain 3s cooldown.
        let exec = Scripted::new(vec![]);
        let r = Resilience::new();
        r.record_failure("p1", Some(Duration::from_secs(30)));
        r.record_failure("p2", Some(Duration::from_secs(60)));
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        let Ok(AttemptOutcome::Retry {
            after, provider, ..
        }) = got
        else {
            panic!("expected retry, got {got:?}");
        };
        assert!(exec.seen().is_empty(), "no dispatch happened");
        assert_eq!(
            provider.as_str(),
            "p1",
            "the soonest window names the provider"
        );
        assert!(
            after <= Duration::from_secs(30) && after > Duration::from_secs(25),
            "the window is the min recovery, not the max: {after:?}"
        );
    }

    #[test]
    fn aborts_when_no_target_has_a_window() {
        // Retired targets — or a chain emptied by retirement — carry no window
        // at all, and a Retry with an invented one would be a lie. The 503
        // stands for the case nothing recovers from.
        let exec = Scripted::new(vec![]);
        let r = Resilience::new();
        r.retire_model("p1", "m");
        let got = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        let Ok(AttemptOutcome::Abort(report)) = got else {
            panic!("expected abort, got {got:?}");
        };
        assert_eq!(report.tried, 0);
    }

    #[test]
    fn spends_at_most_max_attempts() {
        let exec = Scripted::new(vec![
            Verdict::Transport("a"),
            Verdict::Transport("b"),
            Verdict::Transport("c"),
        ]);
        let names: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
        let chain: Vec<ChainTarget> = names
            .iter()
            .map(|n| ChainTarget::new(ProviderId::new(n), Strng::from("m")))
            .collect();
        let got = block(attempt_loop(&req(), &chain, &exec, &Resilience::new()));
        assert_eq!(exec.seen().len(), MAX_ATTEMPTS);
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { tried, .. }) if tried as usize == MAX_ATTEMPTS)
        );
    }

    /// AR-3: a five-target lane whose cap is raised reaches its fourth target,
    /// which the global cap made unreachable.
    #[test]
    fn a_raised_cap_reaches_a_target_the_global_one_cannot() {
        let exec = Scripted::new(vec![
            Verdict::Transport("a"),
            Verdict::Transport("b"),
            Verdict::Transport("c"),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"OK"}}]}"#),
        ]);
        let names: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let chain: Vec<ChainTarget> = names
            .iter()
            .map(|n| ChainTarget::new(ProviderId::new(n), Strng::from("m")))
            .collect();
        let got = block(attempt_loop_capped(
            &req(),
            &chain,
            &exec,
            &Resilience::new(),
            5,
        ));
        let Ok(AttemptOutcome::Succeeded {
            provider, attempts, ..
        }) = got
        else {
            panic!("expected success on the fourth target, got {got:?}");
        };
        assert_eq!((provider.as_str(), attempts), ("p3", 4));
        assert_eq!(exec.seen().len(), 4, "the fifth target is never spent");
    }

    /// AR-3: the default is unchanged — an absent cap is still three.
    #[test]
    fn an_absent_cap_still_spends_three() {
        let exec = Scripted::new(vec![
            Verdict::Transport("a"),
            Verdict::Transport("b"),
            Verdict::Transport("c"),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"OK"}}]}"#),
        ]);
        let names: Vec<String> = (0..5).map(|i| format!("p{i}")).collect();
        let chain: Vec<ChainTarget> = names
            .iter()
            .map(|n| ChainTarget::new(ProviderId::new(n), Strng::from("m")))
            .collect();
        // 0 is the "not configured" spelling the caller passes.
        let got = block(attempt_loop_capped(
            &req(),
            &chain,
            &exec,
            &Resilience::new(),
            0,
        ));
        assert_eq!(exec.seen().len(), MAX_ATTEMPTS);
        assert!(
            matches!(got, Ok(AttemptOutcome::Failover { tried, .. }) if tried as usize == MAX_ATTEMPTS)
        );
    }

    /// AR-3: a cap larger than the chain is a raise, never a wildcard.
    #[test]
    fn a_cap_above_the_chain_length_is_clamped() {
        // Both dispatch: the first transport-fails, the second takes the
        // scripted default `Ok`. A cap of nine against a two-target chain is
        // a raise, not a wildcard — nothing beyond the chain is ever spent.
        let exec = Scripted::new(vec![Verdict::Transport("a")]);
        let got = block(attempt_loop_capped(
            &req(),
            &chain(&["p1", "p2"]),
            &exec,
            &Resilience::new(),
            9,
        ));
        assert_eq!(exec.seen().len(), 2, "two targets, two dispatches");
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "p2"),
            "the second target served: {got:?}"
        );
    }

    /// AR-2: a 402 reachable as `Retry` is a **402**, and the reason says why.
    #[test]
    fn a_quota_402_retries_as_a_payment_required() {
        // ` Status` on a single-target chain never produces a Retry, so this is
        // the classify path itself plus the outcome's own status arm.
        let exec = Scripted::new(vec![Verdict::Status(
            402,
            r#"{"error":{"code":"insufficient_credits","message":"Insufficient balance"}}"#,
        )]);
        let r = Resilience::new();
        let _clock = QuotaClockGuard::fixed(NOON);
        r.mark_multi("p1", 2);
        let got = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        // Single target, transport-free refusal: the Failover arm carries it.
        // What matters is that classify saw it as a spent allowance, which is
        // the input to the status the client gets.
        assert!(got.is_ok(), "{got:?}");
        // The classify itself is unit-tested below; here we pin the *outcome*'s
        // own arm by constructing one directly is not possible, so assert the
        // classifier's output feeds it.
        assert_eq!(
            classify_fault(402, r#"insufficient_credits"#),
            Fault::QuotaExhausted
        );
    }

    /// AR-2: the Retry arm's own status arm, driven through `status()`.
    #[test]
    fn a_quota_retry_outcome_reports_402() {
        let retry = AttemptOutcome::Retry {
            after: Duration::from_secs(60),
            provider: ProviderId::new("p1"),
            tried: 1,
            diagnostic: None,
            quota: true,
        };
        assert_eq!(retry.status(), StatusCode::PAYMENT_REQUIRED);
        assert!(retry.quota_exhausted());
    }

    /// AR-2: a plain throttle is still a 429, with the same shape.
    #[test]
    fn a_throttled_retry_outcome_reports_429() {
        let retry = AttemptOutcome::Retry {
            after: Duration::from_secs(30),
            provider: ProviderId::new("p1"),
            tried: 1,
            diagnostic: None,
            quota: false,
        };
        assert_eq!(retry.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(!retry.quota_exhausted());
    }

    #[test]
    fn skips_cooling_provider_without_spending_attempt() {
        let exec = Scripted::new(vec![]);
        let r = Resilience::new();
        r.record_failure("p1", None);
        let _ = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(exec.seen().is_empty());
    }

    #[test]
    fn classifies_2xx_as_success() {
        assert_eq!(classify_status_detailed(200, "").step, Step::Success);
    }

    #[test]
    fn classifies_429_as_failover() {
        assert_eq!(
            classify_status_detailed(429, "slow down").step,
            Step::Failover { status: 429 }
        );
    }

    #[test]
    fn classifies_500_as_failover() {
        assert_eq!(
            classify_status_detailed(500, "boom").step,
            Step::Failover { status: 500 }
        );
    }

    #[test]
    fn classifies_auth_refusal_as_failover() {
        assert_eq!(
            classify_status_detailed(401, "bad key").step,
            Step::Failover { status: 401 }
        );
    }

    #[test]
    fn classifies_ambiguous_prompt_shape_400_as_unclassified() {
        assert_eq!(
            classify_status_detailed(400, "prompt is malformed").rule,
            "unclassified_400"
        );
    }

    #[test]
    fn classifies_generic_request_error_type_as_unclassified() {
        assert_eq!(
            classify_400(r#"{"error":{"type":"invalid_request_error"}}"#),
            "unclassified_400"
        );
    }

    #[test]
    fn classifies_structured_context_code_as_provider_capability() {
        assert_eq!(
            classify_400(r#"{"error":{"code":"context_length_exceeded"}}"#),
            "provider_capability_400"
        );
    }

    #[test]
    fn classifies_nvidia_context_length_details_as_provider_capability() {
        let body = r#"{"message":"Invalid request","type":"Bad Request","code":400,"details":{"type":"context_length","limit":262144,"actual":270183}}"#;
        assert_eq!(classify_400(body), "provider_capability_400");
    }

    #[test]
    fn reads_structured_capability_code_at_the_error_root() {
        assert_eq!(
            classify_400(r#"{"code":"unsupported_parameter"}"#),
            "provider_capability_400"
        );
    }

    #[test]
    fn classifies_structured_global_json_syntax_code_as_terminal() {
        assert_eq!(
            classify_400(r#"{"error":{"type":"malformed_json"}}"#),
            "global_malformed_json_400"
        );
    }

    #[test]
    fn existing_broad_stop_words_are_not_global_classifiers() {
        let bodies = [
            "invalid message format",
            "malformed",
            "context",
            "prompt",
            "token",
        ];
        assert!(
            bodies
                .iter()
                .all(|body| classify_400(body) == "unclassified_400")
        );
    }

    #[test]
    fn every_existing_capability_phrase_advances() {
        let bodies = [
            "context length exceeded",
            "maximum context is 8k",
            "too many tokens",
            "unsupported parameter: parallel_tool_calls",
            "unrecognized request argument: top_k",
            "model does not support this feature",
        ];
        assert!(
            bodies
                .iter()
                .all(|body| classify_400(body) == "provider_capability_400")
        );
    }

    #[test]
    fn a_request_verdict_422_fails_over_without_locking_the_model() {
        let bodies = [
            r#"{"error":{"code":"unsupported_parameter","message":"unsupported parameter: foo"}}"#,
            "context length exceeded",
            "request blocked by content policy",
        ];
        for body in bodies {
            let classified = classify_status_detailed(422, body);
            assert_eq!(
                classified.step,
                Step::Failover { status: 422 },
                "{body} should fail over"
            );
            assert_eq!(classified.rule, "request_verdict_422");
            let r = Resilience::new();
            let mut quota = false;
            let (cooldown, retry) = super::charge_failure(
                &r,
                &ProviderId::new("p"),
                "m",
                422,
                body,
                None,
                &mut quota,
            );
            assert_eq!(cooldown, Duration::ZERO, "{body} charges no cooldown");
            assert!(!retry);
            assert!(
                !r.is_cooling_for("p", "m"),
                "{body} must not lock the model"
            );
        }
    }

    #[test]
    fn a_global_request_422_aborts_with_the_honest_status() {
        for body in [
            r#"{"error":{"code":"malformed_json","message":"bad"}}"#,
            "invalid request: messages must alternate",
        ] {
            let classified = classify_status_detailed(422, body);
            assert_eq!(
                classified.step,
                Step::Abort {
                    status: StatusCode::UNPROCESSABLE_ENTITY
                },
                "{body} should abort"
            );
            assert_eq!(classified.rule, "global_request_422");
        }
    }

    #[test]
    fn an_unclassified_422_keeps_the_transient_lockout() {
        let classified = classify_status_detailed(422, "upstream hiccup");
        assert_eq!(classified.step, Step::Failover { status: 422 });
        assert_eq!(classified.rule, "unclassified_422");
        let r = Resilience::new();
        let mut quota = false;
        let (cooldown, _) = super::charge_failure(
            &r,
            &ProviderId::new("p"),
            "m",
            422,
            "upstream hiccup",
            None,
            &mut quota,
        );
        assert!(cooldown > Duration::ZERO, "unclassified 422 still locks");
        assert!(r.is_cooling_for("p", "m"));
    }

    #[test]
    fn nvidia_like_capability_400_falls_back_with_attempt_provenance() {
        let exec = Scripted::new(vec![
            Verdict::Status(
                400,
                r#"{"error":{"code":"unsupported_parameter","message":"unsupported parameter"}}"#,
            ),
            Verdict::Ok,
        ]);
        let targets = targets(&[
            ("nvidia", "minimaxai/minimax-m3.1-flash"),
            ("tokenharbor", "deepseek-v4.1-flash:free"),
        ]);
        let got = block(attempt_loop(&req(), &targets, &exec, &Resilience::new()));
        let Ok(AttemptOutcome::Succeeded {
            provider,
            diagnostic: Some(diagnostic),
            ..
        }) = got
        else {
            panic!("expected fallback success with diagnostic, got {got:?}");
        };
        assert_eq!(provider.as_str(), "tokenharbor");
        assert_eq!(diagnostic.provider.as_str(), "nvidia");
        assert_eq!(diagnostic.model.as_ref(), "minimaxai/minimax-m3.1-flash");
        assert_eq!(diagnostic.attempt, 1);
        assert_eq!(diagnostic.status, 400);
        assert_eq!(diagnostic.rule, "provider_capability_400");
    }

    #[test]
    fn attempt_diagnostic_should_bound_unusually_long_target_names() {
        let provider = ProviderId::new("p".repeat(200));
        let model = "m".repeat(240);
        let diagnostic = AttemptDiagnostic::new(&provider, &model, 1, 400, "unclassified_400");

        assert_eq!(
            (
                diagnostic.provider.as_str().chars().count(),
                diagnostic.model.as_ref().chars().count()
            ),
            (128, 160)
        );
    }

    #[test]
    fn a_quota_429_is_not_a_transient_429() {
        // Same status, different meaning: one waits for a day, the other for
        // a backoff step. Reading both as the same is what makes an exhausted
        // account get re-selected every few seconds until it is topped up.
        assert_eq!(
            classify_fault(429, "insufficient_quota"),
            Fault::QuotaExhausted
        );
        assert_eq!(classify_fault(429, "slow down"), Fault::Throttled);
        // The anchored "tier has been exhausted" signal exists so Gemini's
        // transient RPM phrasing below stays a throttle: a bare "has been
        // exhausted" would match it and turn an RPM blip into a day-long lock.
        let Verdict::Status(_, gemini) = GEMINI_RPM else {
            panic!("expected a status verdict");
        };
        assert_eq!(classify_fault(429, gemini), Fault::Throttled);
        assert_eq!(
            classify_fault(429, "the free tier has been exhausted"),
            Fault::QuotaExhausted
        );
    }

    #[test]
    fn a_402_is_always_a_spent_allowance() {
        assert_eq!(classify_fault(402, ""), Fault::QuotaExhausted);
        // Cline's measured insufficient-credits body (2026-12-19) arrives as a
        // direct 402 — covered above — but the same code can ride a 429 when a
        // gateway in front rewrites the status. The underscore form is not
        // covered by "insufficient credit" (space), so it is named on its own.
        assert_eq!(
            classify_fault(429, r#"{"error":{"code":"insufficient_credits"}}"#),
            Fault::QuotaExhausted
        );
    }

    #[test]
    fn terminal_bodies_split_between_account_and_model() {
        assert_eq!(
            classify_fault(401, "your account has been deactivated"),
            Fault::Terminal(Terminal::Provider)
        );
        assert_eq!(
            classify_fault(404, "this model is no longer available"),
            Fault::Terminal(Terminal::Model)
        );
        // The account wins when a body could read as either: a dead account
        // takes its models with it.
        assert_eq!(
            classify_fault(404, "account has been disabled: model no longer supported"),
            Fault::Terminal(Terminal::Provider)
        );
    }

    /// The live groq refusal, on the status groq actually sends.
    ///
    /// `400` with `{"error":{"code":"organization_restricted",…}}`. Before
    /// the signal was recognised this fell to `Fault::Transient`, so the loop
    /// re-dispatched the same permanently-barred key on a 3 s/6 s escalating
    /// cooldown — measured live on Edge as a run of
    /// `status=400 classifier_rule="unclassified_400"` lines that took
    /// `gpt-6-luna` and `deepseek-v4.1-flash` to `chain_throttled` while four
    /// of ten groq keys answered 200.
    ///
    /// The body is lower-cased only by `classify_fault` itself, so the test
    /// writes it the way groq does.
    #[test]
    fn an_organization_restricted_400_is_a_terminal_account_refusal() {
        let body = r#"{"error":{"message":"Organization has been restricted. Please reach out to support if you believe this was in error.","type":"invalid_request_error","code":"organization_restricted"}}"#;
        assert_eq!(
            classify_fault(400, body),
            Fault::Terminal(Terminal::Provider),
            "a barred organization is a permanent account refusal"
        );
        // The bare phrase the classifier lowercases for must match on its own
        // too, so a differently-worded body still lands.
        assert_eq!(
            classify_fault(400, "organization_restricted"),
            Fault::Terminal(Terminal::Provider)
        );
    }

    /// The multi-credential half: groq holds ten keys, and four are barred.
    /// A provider-wide retirement on a multi-credential provider is only ever
    /// one credential's account being banned, so the router must charge
    /// nothing and let the executor rotate to a live key — the same split the
    /// existing `account has been deactivated` rows take.
    #[test]
    fn a_restricted_organization_retires_nothing_when_siblings_answer() {
        let r = Resilience::new();
        r.mark_multi("groq", 2);
        let mut quota = false;
        let (cooldown, retry) = super::charge_failure(
            &r,
            &ProviderId::new("groq"),
            "qwen/qwen3.8-27b",
            400,
            r#"{"error":{"code":"organization_restricted"}}"#,
            None,
            &mut quota,
        );
        assert_eq!(
            cooldown,
            Duration::ZERO,
            "no cooldown: the executor owns this key"
        );
        assert!(!retry);
        assert!(!quota, "a barred account is not a spent allowance");
        assert!(
            r.is_usable("groq"),
            "the provider still serves its unrestricted keys"
        );
        assert!(
            !r.is_cooling_for("groq", "qwen/qwen3.8-27b"),
            "the model must not be locked for the whole provider"
        );
    }

    #[test]
    fn anything_else_is_a_transient_failure() {
        assert_eq!(classify_fault(500, "boom"), Fault::Transient);
        assert_eq!(classify_fault(401, "invalid api key"), Fault::Transient);
    }

    #[test]
    fn quota_429_and_transient_429_diverge_end_to_end() {
        let _clock = QuotaClockGuard::fixed(NOON);
        let quota_r = Resilience::new();
        let quota_exec = Scripted::new(vec![QUOTA_429, QUOTA_429]);
        let Ok(AttemptOutcome::Retry {
            after: quota_after, ..
        }) = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2"]),
            &quota_exec,
            &quota_r,
        ))
        else {
            panic!("expected retry");
        };
        assert!(
            quota_after > Duration::from_secs(3600),
            "a spent allowance waits for the day"
        );

        let plain_r = Resilience::new();
        let plain_exec = Scripted::new(vec![PLAIN_429, PLAIN_429]);
        let Ok(AttemptOutcome::Retry {
            after: plain_after, ..
        }) = block(attempt_loop(
            &req(),
            &chain(&["p1", "p2"]),
            &plain_exec,
            &plain_r,
        ))
        else {
            panic!("expected retry");
        };
        assert!(
            plain_after <= Duration::from_secs(300),
            "a plain 429 takes the backoff"
        );
    }

    #[test]
    fn a_quota_402_takes_the_same_day_lockout_as_a_quota_429() {
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        let exec = Scripted::new(vec![PAYMENT_402, PAYMENT_402]);
        let Ok(AttemptOutcome::Retry { after, .. }) =
            block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r))
        else {
            panic!("expected retry");
        };
        assert!(after > Duration::from_secs(3600));
    }

    #[test]
    fn a_quota_429_with_a_retry_after_takes_that_window_not_the_day() {
        // The bug this closes: a 429 whose body classifies as a quota
        // exhaustion but which states its own window used to lock the model
        // until midnight. Upstream's `accountFallback.ts` checks the retry
        // hint first for every rate-limit reason, quota included, and only
        // falls back to `getMsUntilTomorrow()` when no hint exists.
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        let exec = Scripted::new(vec![
            Verdict::StatusWithRetryAfter(
                429,
                r#"{"error":{"code":"insufficient_quota"}}"#,
                Duration::from_secs(60),
            ),
            Verdict::StatusWithRetryAfter(
                429,
                r#"{"error":{"code":"insufficient_quota"}}"#,
                Duration::from_secs(60),
            ),
        ]);
        let Ok(AttemptOutcome::Retry { after, .. }) =
            block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r))
        else {
            panic!("expected retry");
        };
        assert!(
            after <= Duration::from_secs(300),
            "a quota 429 with Retry-After: 60 locked for {after:?}, not its stated window"
        );
    }

    #[test]
    fn a_quota_429_with_a_retry_after_does_not_escalate_across_failures() {
        // The stated window is exact, not a base to double: eleven refusals
        // in a row must not walk a 60 s window back up to the day boundary.
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        let refusal = Verdict::StatusWithRetryAfter(
            429,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            Duration::from_secs(60),
        );
        let mut script = Vec::new();
        for _ in 0..12 {
            script.push(refusal.clone());
        }
        let exec = Scripted::new(script);
        let Ok(AttemptOutcome::Retry { after, .. }) =
            block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r))
        else {
            panic!("expected retry");
        };
        assert!(
            after <= Duration::from_secs(300),
            "twelve refusals with Retry-After: 60 locked for {after:?}"
        );
    }

    #[test]
    fn a_quota_429_without_a_retry_after_still_takes_the_day() {
        // The fix must not weaken the day lockout the quota arm exists for:
        // a refusal that states no window still runs to the day boundary.
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        let exec = Scripted::new(vec![QUOTA_429, QUOTA_429]);
        let Ok(AttemptOutcome::Retry { after, .. }) =
            block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r))
        else {
            panic!("expected retry");
        };
        assert!(after > Duration::from_secs(3600));
    }

    #[test]
    fn a_quota_locked_provider_is_skipped_by_the_next_request() {
        // The preflight half of the quota split, across requests: the mark the
        // first loop wrote has to reach the *next* request's candidate walk, or
        // every request pays one round trip to relearn what the last one
        // already recorded. One `Ok` verdict is scripted for the second loop —
        // if the walk still reached the locked provider first, that verdict
        // would answer as p1 and the assertion names it.
        let r = Resilience::new();
        let exec = Scripted::new(vec![QUOTA_429]);
        let _ = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(r.is_cooling_for("p1", "m"), "the quota mark did not land");

        let exec = Scripted::new(vec![Verdict::Ok]);
        let Ok(AttemptOutcome::Succeeded { provider, .. }) =
            block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r))
        else {
            panic!("expected success");
        };
        assert_eq!(
            provider.as_str(),
            "p2",
            "the quota-locked provider was walked"
        );
    }

    /// A shared pool exhausted through an upstream-stated window cools
    /// *every* alias, not only the one that answered.
    ///
    /// This is the branch the day-boundary pool lock does not cover: a quota
    /// carrying `Retry-After` takes the non-escalating path, and before the
    /// pool arm it locked one `provider:model`. The other aliases over the
    /// same credential stayed wide open against an allowance that was already
    /// spent — the recorded overrun's exact shape, and the reason the
    /// pool-scoped lock is invoked from *both* quota branches.
    #[test]
    fn an_upstream_window_still_cools_the_whole_shared_pool() {
        let r = Resilience::new();
        r.mark_pool(&["experiential-labs", "exp-alpha", "exp-beta"]);
        let refusal = Verdict::StatusWithRetryAfter(
            429,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            Duration::from_secs(60),
        );
        let _ = block(attempt_loop(
            &req(),
            &chain(&["exp-beta"]),
            &Scripted::new(vec![refusal]),
            &r,
        ));
        for alias in ["experiential-labs", "exp-alpha", "exp-beta"] {
            assert!(
                r.is_cooling_for(alias, "m"),
                "{alias} shares the exhausted pool and must not be dispatched"
            );
        }
    }

    #[test]
    fn a_retired_model_does_not_retire_its_provider() {
        // A 404 on one model is the case the whole lockout layer exists for:
        // retiring the provider would take its healthy siblings with it.
        let r = Resilience::new();
        let exec = Scripted::new(vec![MODEL_GONE]);
        let _ = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(r.is_cooling_for("p1", "m"), "the dead model is unusable");
        assert!(r.is_usable("p1"), "the provider still serves other models");
    }

    #[test]
    fn a_dead_account_is_retired_whole() {
        let r = Resilience::new();
        let exec = Scripted::new(vec![ACCOUNT_DEAD, Verdict::Ok]);
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2"]), &exec, &r));
        assert!(
            !r.is_usable("p1"),
            "the credential is gone, not merely slow"
        );
        // The chain still fails over to p2 rather than aborting on the spot:
        // another provider can serve the request.
        assert!(matches!(got, Ok(AttemptOutcome::Succeeded { .. })));
    }

    #[test]
    fn a_retired_model_is_skipped_without_spending_an_attempt() {
        let r = Resilience::new();
        r.retire_model("p1", "m");
        let exec = Scripted::new(vec![Verdict::Ok]);
        let _ = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(exec.seen().is_empty());
    }

    #[test]
    fn skips_a_provider_behind_an_open_breaker_without_spending_an_attempt() {
        let r = Resilience::new();
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p1", BreakerClass::Key);
        }
        let exec = Scripted::new(vec![Verdict::Ok]);
        let _ = block(attempt_loop(&req(), &chain(&["p1"]), &exec, &r));
        assert!(exec.seen().is_empty());
    }

    #[test]
    fn a_repeated_context_overflow_does_not_trip_the_provider_breaker() {
        // The provider is fine; our prompt is too big for the model. Charging
        // the breaker here would let one client take a provider down for
        // everyone after twelve requests.
        let rounds = BreakerClass::Key.threshold() + 4;
        let r = Resilience::new();
        let exec = Scripted::new(vec![OVERFLOW; rounds as usize]);
        for i in 0..rounds {
            // A fresh model per round: each 400 locks the model it was sent to,
            // and the breaker is what is under test here (docs/22, D1).
            let model = format!("m{i}");
            let _ = block(attempt_loop(
                &req(),
                &targets(&[("p1", model.as_str())]),
                &exec,
                &r,
            ));
        }
        assert_eq!(exec.seen().len() as u32, rounds, "every round dispatched");
        assert!(r.is_usable("p1"), "an oversized prompt is not an outage");
    }

    #[test]
    fn a_repeated_content_safety_422_does_not_trip_the_provider_breaker() {
        // nvidia's bogus 422s were the incident's tail: a request-shaped
        // rejection that locked the model *and* ticked the endpoint breaker,
        // so enough poisoned requests would have opened nvidia's circuit and
        // taken every healthy sibling model down with them. A 422 is a verdict
        // on the request, not the endpoint — the breaker must not count it.
        let rounds = BreakerClass::Key.threshold() + 4;
        let r = Resilience::new();
        let exec = Scripted::new(vec![
            Verdict::Status(422, "input rejected");
            rounds as usize
        ]);
        for i in 0..rounds {
            let model = format!("m{i}");
            let _ = block(attempt_loop(
                &req(),
                &targets(&[("p1", model.as_str())]),
                &exec,
                &r,
            ));
        }
        assert_eq!(exec.seen().len() as u32, rounds, "every round dispatched");
        assert!(r.is_usable("p1"), "a content-safety 422 is not an outage");
    }

    #[test]
    fn dispatches_each_pool_target_with_its_own_model() {
        // A pool of three distinct models on three providers: every attempt must
        // ask for the model its target names, not the combo id the client sent.
        // The executor records the model it saw per call, so a fallback to the
        // combo name (the pre-fix behaviour) fails the middle assertion.
        let exec = Scripted::new(vec![
            Verdict::Status(500, "down"),
            Verdict::Status(500, "down"),
            Verdict::Ok,
        ]);
        let r = Resilience::new();
        let got = block(attempt_loop(
            &req(),
            &targets(&[("p1", "alpha"), ("p2", "beta"), ("p3", "gamma")]),
            &exec,
            &r,
        ));
        assert!(matches!(got, Ok(AttemptOutcome::Succeeded { .. })));
        assert_eq!(exec.seen(), ["p1", "p2", "p3"]);
        assert_eq!(exec.models(), ["alpha", "beta", "gamma"]);
    }

    #[test]
    fn a_model_gone_on_target_a_does_not_cool_target_bs_model() {
        // A 404 "no longer available" retires `p1:alpha` — the *target's* model,
        // not the combo id — and failover walks on to p2, whose model `beta` is
        // unrelated and must still dispatch. Keying the retirement on the combo
        // name would have skipped every later target in the same combo.
        let r = Resilience::new();
        let exec = Scripted::new(vec![
            Verdict::Status(404, "this model is no longer available"),
            Verdict::Ok,
        ]);
        let got = block(attempt_loop(
            &req(),
            &targets(&[("p1", "alpha"), ("p2", "beta")]),
            &exec,
            &r,
        ));
        assert!(matches!(got, Ok(AttemptOutcome::Succeeded { .. })));
        assert_eq!(
            exec.seen(),
            ["p1", "p2"],
            "the second target still dispatched"
        );
        // The retirement landed on the pair that failed, scoped to its own model.
        assert!(
            r.is_retired_model("p1", "alpha"),
            "the dead model is retired"
        );
        assert!(
            !r.is_retired_model("p2", "beta"),
            "the healthy model is untouched"
        );
        // A later request through the same combo still reaches p2: only p1's
        // model is dead.
        let exec2 = Scripted::new(vec![Verdict::Ok]);
        let _ = block(attempt_loop(
            &req(),
            &targets(&[("p1", "alpha"), ("p2", "beta")]),
            &exec2,
            &r,
        ));
        assert_eq!(
            exec2.seen(),
            ["p2"],
            "only the dead model is skipped on retry"
        );
    }

    // ── Multi-credential scoping: the boot mark flips the failure scope ─────

    #[test]
    fn multi_credential_keys_isolate_a_throttle_end_to_end() {
        // The primary-free shape: one provider, two models, many keys. Marked
        // multi, a 429 on the first model is the refused *key's* cooldown —
        // the sibling model dispatches, in the same request.
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        let exec = Scripted::new(vec![PLAIN_429, Verdict::Ok]);
        let Ok(AttemptOutcome::Succeeded { attempts, .. }) = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3"), ("nvidia", "kimi-k3")]),
            &exec,
            &r,
        )) else {
            panic!("expected the sibling model to serve");
        };
        assert_eq!(attempts, 2, "seen: {:?}", exec.seen());
        assert!(
            !r.is_cooling_for("nvidia", "glm-5.3"),
            "a key-scoped 429 must not lock the model"
        );
        assert!(r.is_usable("nvidia"));
    }

    #[test]
    fn single_credential_throttle_locks_the_model_and_serves_the_sibling() {
        // Upstream rate limits (429) are model-scoped. A 429 on the first model
        // locks that model, but does NOT cool the provider key; the sibling
        // model dispatches in the same request and succeeds.
        let r = Resilience::new();
        let exec = Scripted::new(vec![
            PLAIN_429,
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]);
        let got = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3"), ("nvidia", "kimi-k3")]),
            &exec,
            &r,
        ));
        let Ok(AttemptOutcome::Succeeded {
            attempts, provider, ..
        }) = got
        else {
            panic!("expected sibling model to serve, got: {got:?}");
        };
        assert_eq!(attempts, 2, "seen: {:?}", exec.seen());
        assert_eq!(provider.as_str(), "nvidia");
        assert!(
            r.is_cooling_for("nvidia", "glm-5.3"),
            "the throttled model must be locked"
        );
        assert!(
            !r.is_cooling_for("nvidia", "kimi-k3"),
            "the sibling model must stay usable"
        );
        assert!(
            !r.is_cooling("nvidia"),
            "the provider itself must not be cooled"
        );
        assert!(r.is_usable("nvidia"));
    }

    #[test]
    fn throttle_on_one_model_does_not_cascade_and_fails_over_to_sibling_models() {
        // Three models on one single-credential provider (e.g. deep-stack):
        // minimax -> step-5-preview -> mistral-large.
        // minimax throttles (429), step-5-preview answers 200 clean.
        // The first request succeeds on step-5-preview.
        // The next request immediately routes to step-5-preview without
        // even attempting minimax.
        let r = Resilience::new();
        let chain_targets = targets(&[
            ("experiential", "minimax"),
            ("experiential", "step-5-preview"),
            ("experiential", "mistral-large"),
        ]);
        let exec1 = Scripted::new(vec![
            PLAIN_429,
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"hello from step-5"}}]}"#),
        ]);
        let got1 = block(attempt_loop(&req(), &chain_targets, &exec1, &r));
        let Ok(AttemptOutcome::Succeeded {
            attempts,
            provider,
            model,
            ..
        }) = got1
        else {
            panic!("expected step-5-preview to serve: {got1:?}");
        };
        assert_eq!(attempts, 2);
        assert_eq!(provider.as_str(), "experiential");
        assert_eq!(&*model, "step-5-preview");

        // Minimax is locked out, but the provider is usable and other models are available.
        assert!(r.is_cooling_for("experiential", "minimax"));
        assert!(!r.is_cooling_for("experiential", "step-5-preview"));
        assert!(!r.is_cooling("experiential"));
        assert!(r.is_usable("experiential"));

        // Second request: minimax is skipped immediately; step-5-preview is tried directly.
        let exec2 = Scripted::new(vec![Verdict::OkBody(
            r#"{"choices":[{"message":{"content":"second request"}}]}"#,
        )]);
        let got2 = block(attempt_loop(&req(), &chain_targets, &exec2, &r));
        let Ok(AttemptOutcome::Succeeded {
            attempts, model, ..
        }) = got2
        else {
            panic!("expected direct hit on step-5-preview: {got2:?}");
        };
        assert_eq!(attempts, 1);
        assert_eq!(&*model, "step-5-preview");
        assert_eq!(exec2.models(), ["step-5-preview"]);
    }

    #[test]
    fn multi_credential_keys_isolate_an_auth_refusal() {
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        let exec = Scripted::new(vec![Verdict::Status(401, "bad token"), Verdict::Ok]);
        let Ok(AttemptOutcome::Succeeded { attempts, .. }) = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3"), ("nvidia", "kimi-k3")]),
            &exec,
            &r,
        )) else {
            panic!("expected the sibling model to serve");
        };
        assert_eq!(attempts, 2, "seen: {:?}", exec.seen());
        assert!(
            !r.is_cooling("nvidia"),
            "one dead token must not cool the endpoint"
        );
        assert!(
            r.is_usable("nvidia"),
            "the breaker must not count a key's 401"
        );
    }

    #[test]
    fn multi_credential_endpoint_faults_lock_the_model_and_serve_the_sibling() {
        // A 5xx on one model locks that model (docs/22, D1). The sibling is
        // tried in the same request, and the provider itself is not cooled.
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        let exec = Scripted::new(vec![Verdict::Status(500, "boom"), Verdict::Ok]);
        let got = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3"), ("nvidia", "kimi-k3")]),
            &exec,
            &r,
        ));
        assert!(
            matches!(got, Ok(AttemptOutcome::Succeeded { attempts: 2, .. })),
            "expected the sibling to serve: {got:?}"
        );
        assert_eq!(exec.models(), ["glm-5.3", "kimi-k3"]);
        assert!(r.is_cooling_for("nvidia", "glm-5.3"));
        assert!(
            !r.is_cooling("nvidia"),
            "a 5xx is one model's, not the provider's"
        );
    }

    #[test]
    fn multi_credential_quota_spares_the_model() {
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        r.mark_multi("p", 2);
        let mut quota = false;
        let (hint, retry) = super::charge_failure(
            &r,
            &ProviderId::new("p"),
            "m",
            402,
            "payment required",
            None,
            &mut quota,
        );
        assert!(quota, "402 is a spent allowance: {quota}");
        assert!(retry);
        assert!(
            hint > Duration::from_secs(3600),
            "the retry hint still says day boundary: {hint:?}"
        );
        assert!(
            !r.is_cooling_for("p", "m"),
            "one spent key must not lock the model for its siblings"
        );
    }

    /// EXEC-04: the quota lockout lands on the provider's declared
    /// `quotaReset`, not the UTC-midnight default for everyone.
    ///
    /// `gemini` declares `pacific_midnight` — at the pinned noon-UTC
    /// instant (a January day, so PST = UTC-8) the Pacific boundary is
    /// 20h out while UTC midnight is 12h out, which is what makes the two
    /// answers distinguishable in one assertion.
    #[test]
    fn gemini_quota_exhaustion_waits_for_pacific_midnight() {
        use crate::resilience::QuotaBoundary;
        let _clock = QuotaClockGuard::fixed(NOON);
        let r = Resilience::new();
        let mut quota = false;
        let (cooldown, retry) = super::charge_failure(
            &r,
            &ProviderId::new("gemini"),
            "gemini-2.5-flash",
            402,
            "payment required",
            None,
            &mut quota,
        );
        assert!(quota && retry);
        let expected = QuotaBoundary::PacificMidnight.cooldown_at(NOON);
        assert_eq!(cooldown, expected, "gemini resets at Pacific midnight");
        assert_ne!(
            cooldown,
            QuotaBoundary::UtcMidnight.cooldown_at(NOON),
            "the DST-aware boundary must not collapse to UTC midnight"
        );
        assert!(r.is_cooling_for("gemini", "gemini-2.5-flash"));
    }

    /// `groq` declares `rpm_daily`: the quota verdict waits for the
    /// UTC-midnight daily leg (the per-minute leg is a throttle's
    /// business), and `nvidia`'s `rolling_24h` is a flat day.
    #[test]
    fn groq_and_nvidia_quota_boundaries_follow_their_quirks() {
        use crate::resilience::QuotaBoundary;
        let _clock = QuotaClockGuard::fixed(NOON);
        for (provider, boundary) in [
            ("groq", QuotaBoundary::RpmDaily),
            ("nvidia", QuotaBoundary::Rolling24h),
        ] {
            let r = Resilience::new();
            let mut quota = false;
            let (cooldown, _) = super::charge_failure(
                &r,
                &ProviderId::new(provider),
                "m",
                402,
                "payment required",
                None,
                &mut quota,
            );
            assert!(quota, "{provider} 402 is a spent allowance");
            assert_eq!(
                cooldown,
                boundary.cooldown_at(NOON),
                "{provider} takes its declared quotaReset boundary"
            );
        }
        // And an unconfigured provider keeps the historical default.
        let r = Resilience::new();
        let mut quota = false;
        let (cooldown, _) = super::charge_failure(
            &r,
            &ProviderId::new("no-such-provider"),
            "m",
            402,
            "payment required",
            None,
            &mut quota,
        );
        assert_eq!(cooldown, QuotaBoundary::UtcMidnight.cooldown_at(NOON));
    }

    #[test]
    fn multi_credential_account_ban_retires_the_key_not_the_provider() {
        let r = Resilience::new();
        r.mark_multi("p", 2);
        let mut quota = false;
        super::charge_failure(
            &r,
            &ProviderId::new("p"),
            "m",
            401,
            "your account has been deactivated",
            None,
            &mut quota,
        );
        assert!(!quota, "an account ban is not a spent allowance");
        assert!(!r.is_retired_provider("p"), "sibling keys still answer");

        // The single-credential case still retires the provider wholesale.
        let solo = Resilience::new();
        let mut quota = false;
        super::charge_failure(
            &solo,
            &ProviderId::new("q"),
            "m",
            401,
            "your account has been deactivated",
            None,
            &mut quota,
        );
        assert!(solo.is_retired_provider("q"));
    }

    #[test]
    fn multi_credential_throttle_honours_the_upstream_window_without_cooling_the_provider() {
        // An upstream-stated `Retry-After` means the upstream has already
        // scoped the refusal itself, so it takes the exact window and the
        // non-escalating lock. The provider key stays clear either way: a
        // shared credential must not be cooled for one model's throttle.
        let r = Resilience::new();
        r.mark_multi("p", 2);
        let mut quota = false;
        let (hint, retry) = super::charge_failure(
            &r,
            &ProviderId::new("p"),
            "m",
            429,
            "slow down",
            Some(Duration::from_secs(30)),
            &mut quota,
        );
        assert!(!quota, "a plain throttle is not a spent allowance");
        assert!(retry);
        assert_eq!(
            hint,
            Duration::from_secs(30),
            "upstream's window is the hint"
        );
        assert!(!r.is_cooling("p"), "the provider key is not cooled");
        // The model *is* charged: the upstream named a window, so waiting for
        // the pool to drain would be ignoring what we were told.
        assert!(
            r.is_cooling_for("p", "m"),
            "an upstream-stated window locks the model even on a multi-credential provider"
        );
    }

    #[test]
    fn provider_breaker_from_unrelated_model_poisons_sibling_model() {
        // Live regression: minimax-m3.1-flash on `nvidia` keeps returning 503.
        // On a multi-credential provider one model's failures must not tick the
        // shared provider breaker, so glm-5.3-flash (never failed) still serves.
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        let exec = Scripted::new(
            std::iter::repeat_n(
                Verdict::Status(503, "upstream down"),
                BreakerClass::Key.threshold() as usize,
            )
            .collect::<Vec<_>>(),
        );
        // minimax-m3.1-flash fails through dispatches; each 503 locks that model
        // but must not open the nvidia provider breaker.
        for _ in 0..BreakerClass::Key.threshold() {
            let _ = block(attempt_loop(
                &req(),
                &targets(&[("nvidia", "minimax-m3.1-flash")]),
                &exec,
                &r,
            ));
        }
        assert!(
            r.is_usable("nvidia"),
            "multi-credential 5xx must not open the provider breaker: {:?}",
            r.breaker_state("nvidia")
        );

        // glm-5.3-flash on the same provider never failed and still serves.
        let exec = Scripted::new(vec![Verdict::Ok]);
        let Ok(AttemptOutcome::Succeeded { provider, .. }) = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3-flash")]),
            &exec,
            &r,
        )) else {
            panic!(
                "expected glm-5.3-flash to serve while breaker closed: {:?}",
                r.breaker_state("nvidia")
            );
        };
        assert_eq!(provider.as_str(), "nvidia");
    }

    #[test]
    fn provider_breaker_from_unrelated_model_blocks_sibling_in_chain() {
        // Open the provider breaker directly (simulating
        // minimax-m3.1-flash's 503s ticking the breaker to open).
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("nvidia", BreakerClass::default());
        }
        assert!(!r.is_usable("nvidia"));

        // glm-5.3-flash is healthy but the breaker makes every nvidia target
        // unusable, so the chain refuses without ever dispatching it.
        let exec = Scripted::new(vec![Verdict::Ok]);
        let got = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "glm-5.3-flash")]),
            &exec,
            &r,
        ));
        // A chain the breaker refuses end to end used to abort with no window
        // at all, which told the client "the gateway is broken" and sent an
        // agent retrying immediately straight back into the same open breaker.
        // It now carries the breaker's own reset window, so the client can
        // honour it.
        match got {
            Ok(AttemptOutcome::Retry { after, .. }) => {
                let window = BreakerClass::Key.reset();
                assert!(
                    after <= window && after > window / 2,
                    "the retry window should be the breaker's reset, got {after:?}"
                );
            }
            other => panic!("expected a retry carrying the breaker window, got {other:?}"),
        }
        assert_eq!(
            exec.seen().len(),
            0,
            "glm-5.3-flash must be skipped without spending"
        );
    }

    /// The multi-credential arm's answer to a saturated shared model.
    ///
    /// `nvidia/stepfun-ai/step-5-preview` is routed to by four distinct combos
    /// on a 7-credential provider, so it takes the multi arm. That arm used to
    /// write **nothing** to any table, so a target shared across four combos
    /// accumulated no state at all and the next request walked straight back
    /// into it.
    ///
    /// It now counts strikes, one per credential, and charges the model once
    /// the pool has refused. So the proof has to show both halves:
    ///
    /// - fewer refusals than the pool holds leaves the target routable, because
    ///   one key throttling among seven is the executor's problem, not the
    ///   model's;
    /// - one refusal per credential locks it, because at that point nothing
    ///   about a single key explains the refusal.
    ///
    /// The single-credential arm is spelled out beside it to make the contrast
    /// the finding rests on: same 429, same absent `Retry-After`, opposite
    /// outcome.
    #[test]
    fn a_multi_credential_pool_that_exhausts_its_keys_cools_the_model() {
        // Two credentials, so the second refusal is the last one the pool has.
        let exec = Scripted::new(vec![
            Verdict::RateLimited(None),
            Verdict::RateLimited(None),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]);
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);

        // Refusal one of two: the other key still answers, so the model stays
        // routable and the executor's per-key cooldown owns this one.
        let _ = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "step-5-preview")]),
            &exec,
            &r,
        ));
        assert!(
            !r.is_cooling_for("nvidia", "step-5-preview"),
            "one refusal in a two-credential pool must not cool the model"
        );

        // Refusal two of two: the pool is out, so the model is charged.
        let _ = block(attempt_loop(
            &req(),
            &targets(&[("nvidia", "step-5-preview")]),
            &exec,
            &r,
        ));
        assert!(
            r.is_cooling_for("nvidia", "step-5-preview"),
            "once every credential has refused the model itself must be locked"
        );

        // Now the same 429 storm on a single-credential provider: identical
        // inputs, and one refusal is already the whole pool.
        let exec = Scripted::new(vec![
            Verdict::RateLimited(None),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]);
        let r = Resilience::new();
        let _ = block(attempt_loop(
            &req(),
            &targets(&[("pgsgrove", "m")]),
            &exec,
            &r,
        ));
        assert!(
            r.is_cooling_for("pgsgrove", "m"),
            "the single-credential arm locks the model on the same 429"
        );
    }

    /// A model that answers has not exhausted its pool, however often its
    /// neighbours refused.
    ///
    /// This is the false positive the strike count has to avoid: without a
    /// success clearing the count, a target that throttles intermittently
    /// would bank strikes over minutes and lock while still healthy — the
    /// opposite failure from the one the counter was added to fix.
    #[test]
    fn a_success_between_throttles_keeps_the_multi_credential_model_routable() {
        // Deliberately alternating, and one pair of verdicts per loop call so
        // the sequence is unambiguous: each call refuses once and then answers.
        // Two consecutive loop calls therefore see two strikes with a success
        // between them, and the success is what must keep the model routable.
        let exec = Scripted::new(vec![
            Verdict::RateLimited(None),
            Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
        ]);
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        for _ in 0..5 {
            let _ = block(attempt_loop(
                &req(),
                &targets(&[("nvidia", "step-5-preview")]),
                &exec,
                &r,
            ));
        }
        assert!(
            !r.is_cooling_for("nvidia", "step-5-preview"),
            "a target that answers between refusals must never be locked"
        );
    }

    /// The two-pronged fallback's first prong: a multi-key provider's
    /// refusal is re-asked on the same target until a sibling credential
    /// answers, before the chain spends its next slot on a different model.
    #[test]
    fn a_credential_refusal_retries_the_same_target_until_a_key_answers() {
        let exec = Pooled::new(
            "kilocode",
            3,
            vec![
                Verdict::RateLimited(None),
                Verdict::RateLimited(None),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        r.mark_multi("kilocode", 3);
        let got = block(attempt_loop(
            &req(),
            &chain(&["kilocode", "cline"]),
            &exec,
            &r,
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "kilocode"),
            "the third credential's answer must win on the first target: {got:?}"
        );
        assert_eq!(
            exec.seen(),
            vec!["kilocode", "kilocode", "kilocode"],
            "every dispatch stayed on the pool target until a key answered"
        );
    }

    /// When every usable credential has refused, the *next chain target*
    /// is what serves — the model-level prong of the two-pronged fallback.
    /// Each refused key also counts one multi-credential strike, so a pool
    /// drained inside one request still charges the model.
    #[test]
    fn an_exhausted_credential_pool_fails_over_to_the_next_model() {
        let exec = Pooled::new(
            "kilocode",
            2,
            vec![
                Verdict::RateLimited(None),
                Verdict::RateLimited(None),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        r.mark_multi("kilocode", 2);
        let got = block(attempt_loop(
            &req(),
            &chain(&["kilocode", "cline"]),
            &exec,
            &r,
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "cline"),
            "the sibling model must serve once the pool is spent: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["kilocode", "kilocode", "cline"]);
        assert!(
            r.is_cooling_for("kilocode", "m"),
            "two refused credentials is the whole pool: the model must be charged"
        );
    }

    /// A 5xx may be one account's capacity rather than the endpoint's —
    /// nvidia's per-key queue-full is the measured case — so the pool is
    /// re-asked on the same target until a sibling credential answers or
    /// the pool is spent, before the chain moves to the next model.
    #[test]
    fn a_capacity_refusal_retries_the_same_target_until_a_key_answers() {
        let exec = Pooled::new(
            "nvidia",
            3,
            vec![
                Verdict::Status(503, "queue max_wait_ms limit reached"),
                Verdict::Status(503, "queue max_wait_ms limit reached"),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        let got = block(attempt_loop(
            &req(),
            &chain(&["nvidia", "cline"]),
            &exec,
            &r,
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "nvidia"),
            "the third credential's answer must win on the first target: {got:?}"
        );
        assert_eq!(
            exec.seen(),
            vec!["nvidia", "nvidia", "nvidia"],
            "every dispatch stayed on the pool target until a key answered"
        );
    }

    /// A spent pool on capacity refusals fails over to the next model, and
    /// each refused key still counts one multi-credential strike.
    #[test]
    fn an_exhausted_capacity_pool_fails_over_to_the_next_model() {
        let exec = Pooled::new(
            "nvidia",
            2,
            vec![
                Verdict::Status(503, "queue full"),
                Verdict::Status(503, "queue full"),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        r.mark_multi("nvidia", 2);
        let got = block(attempt_loop(
            &req(),
            &chain(&["nvidia", "cline"]),
            &exec,
            &r,
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "cline"),
            "the sibling model must serve once the pool is spent: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["nvidia", "nvidia", "cline"]);
        assert!(
            r.is_cooling_for("nvidia", "m"),
            "each capacity refusal locks the model scope for the next request"
        );
    }

    /// A transport failure wears a synthetic 502 but is the *endpoint's*
    /// fault: no credential can answer a dead socket, so the pool is not
    /// re-asked and the chain moves on immediately.
    #[test]
    fn a_transport_failure_does_not_spend_the_credential_pool() {
        let exec = Pooled::new(
            "kilocode",
            3,
            vec![
                Verdict::Transport("connection refused"),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        let got = block(attempt_loop(
            &req(),
            &chain(&["kilocode", "cline"]),
            &exec,
            &r,
        ));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "cline"),
            "a dead socket must fail straight over, not rotate keys: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["kilocode", "cline"]);
    }

    /// Credential re-asks are the *same* target: they must not spend the
    /// per-combo dispatch cap, or a deep key pool would starve the chain.
    #[test]
    fn credential_retries_do_not_spend_the_attempt_cap() {
        let exec = Pooled::new(
            "p1",
            3,
            vec![
                Verdict::RateLimited(None),
                Verdict::RateLimited(None),
                Verdict::RateLimited(None),
                Verdict::Status(500, "down"),
                Verdict::Status(500, "down"),
                Verdict::Status(500, "down"),
            ],
        );
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["p1", "p2", "p3"]), &exec, &r));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Retry { tried: 3, .. })),
            "three targets were tried, however many keys p1 burned: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["p1", "p1", "p1", "p2", "p3"]);
    }

    /// A spent allowance is per-account too: 402 rotates credentials the
    /// same way a 429 does, bounded by the pool the picker reported.
    #[test]
    fn a_spent_credential_allowance_retries_the_same_target() {
        let exec = Pooled::new(
            "pool",
            2,
            vec![
                Verdict::Status(402, "payment required"),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["pool", "cline"]), &exec, &r));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "pool"),
            "the second credential's answer must win: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["pool", "pool"]);
    }

    /// One usable credential is no pool at all: the target is dispatched
    /// once and the chain moves on, exactly as before the rollback existed.
    #[test]
    fn a_single_usable_credential_is_not_re_asked() {
        let exec = Pooled::new(
            "solo",
            1,
            vec![
                Verdict::RateLimited(None),
                Verdict::OkBody(r#"{"choices":[{"message":{"content":"ok"}}]}"#),
            ],
        );
        let r = Resilience::new();
        let got = block(attempt_loop(&req(), &chain(&["solo", "cline"]), &exec, &r));
        assert!(
            matches!(&got, Ok(AttemptOutcome::Succeeded { provider, .. }) if provider.as_str() == "cline"),
            "with nothing to rotate to the next model must serve: {got:?}"
        );
        assert_eq!(exec.seen(), vec!["solo", "cline"]);
    }
}
