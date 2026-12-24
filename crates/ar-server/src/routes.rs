//! The HTTP routes.
//!
//! One inbound chat pipeline shared by four dialects, plus the read-only
//! endpoints. Per request, in order:
//!
//! 1. **auth** — a credential when a gate is configured (see [`keys`]); nothing
//!    when none is, and then the bind is loopback-only (see
//!    [`crate::app::bind_addr`]).
//! 2. **translate** — [`to_canonical_for_route`], which refuses a body that is not
//!    the dialect the route claims, after [`require_json`] has refused one that is
//!    not JSON at all.
//! 3. **guard** — `ar-guard` stage 1 redacts credentials out of the prompt, stage 2
//!    refuses prompt injection. The *rewritten* body is what continues.
//! 4. **route** — the request `model` selects a combo; an unknown name is a 400
//!    that names the ones that exist. `auto/*` resolves through `ar_route`'s virtual
//!    factory and `simulate_route`.
//! 5. **compress** — `x-ar-compression` resolves a plan through `ar-compress` and
//!    the pipeline that ran is echoed back.
//! 6. **cache** — a non-streaming request is looked up in `ar-cache`; a stream
//!    bypasses, and says so.
//! 7. **attempt loop** — `ar_route::attempt_loop` under the model's own deadline
//!    ([`crate::config::ServerConfig::stream_deadline`]), then `decorate`.
//!
//! A combo's `pool:` bench rides at the tail of its chain, so step 7 walks the
//! bench only once every target has refused.
//!
//! # What the four dialects are not interchangeable in
//!
//! [`Dialect`] is a parameter rather than a path string because three things differ
//! per dialect, and each is a wire format this crate must not invent: the keepalive
//! frame (an Anthropic client resets its watchdog on a real `event: ping` and
//! ignores a comment), the frame that names a truncated stream (Anthropic defines
//! `event: error`; the two OpenAI shapes have no event names at all and must use a
//! bare `data:` line), and the terminator whose absence means the stream was cut.
//! Ollama gets none of the three: its stream is NDJSON, so a keepalive would have
//! to be a JSON line.
//!
//! # The 415 guard and the `Accept` opt-in
//!
//! [`require_json`] runs before the translator, not inside it. A `text/plain` body
//! on a JSON route is a client error at the edge, and the reference gateway's guard
//! is there for the same reason (`chat/completions/route.ts:105-118`): past the edge
//! it becomes a 400 about JSON syntax, which reads as a routing problem and sends
//! an operator to the wrong place.
//!
//! [`accept_forces_stream`] is the mirror of that: a client that sends no `stream`
//! field but names SSE in `Accept` gets a stream. It is a fallback rather than an
//! override, so an explicit `stream: false` still wins — see its own docs.
//!
//! Route shape follows `../OmniRoute/src/app/api/v1/chat/completions/route.ts`:
//! validate, translate, resolve a provider, run the attempt loop, relay, stamp
//! decision headers.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ar_cache::{Cache, CacheKey, CacheState};
use ar_compress::Step;
use ar_route::{
    ArExec, AttemptDiagnostic, AttemptOutcome, AutoCandidate, AutoSelector, BreakerState,
    Candidate, CanonicalRequest, ChainTarget, ChunkStream, CostCeiling, CutFlag, JudgeOutcome,
    JudgePanel, JudgeTarget, ProviderId, Resilience, RouteError, RouteGate, Strategy, Strng,
    pick_filtered, settle_stream, simulate_route, synthesize, virtual_combo,
};
use ar_tokens::ResponseMeta;
use axum::body::Body;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde::Serialize;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::app::AppState;
use crate::config::{DefaultChain, RouteCombo};
use crate::reframe;
use crate::text::{
    COMPRESSION_ECHO, COMPRESSION_HEADER, COMPRESSION_HEADER_ALIAS, GUARD_HEADER, GuardVerdict,
    compress_body, compression_echo, compression_plan_with_alias, guard_body,
};
use crate::translate::to_canonical_for_route;

/// Sticky-session header consumed by `Strategy::Lkgp`.
pub const SESSION_HEADER: &str = "x-ar-session";
/// Routing verdict, for the client and for support.
pub const DECISION_HEADER: &str = "x-ar-decision";
/// Structured last-failure provenance, distinct from `model=` (which names a serving model).
pub const ATTEMPT_DIAGNOSTIC_HEADER: &str = "x-ar-attempt-diagnostic";
/// The cap arm that denied a request: `usd_cap`, `token_cap`, `unpriced`,
/// `unauditable`. The arm, never the amounts — the operator knows their own
/// numbers, and a header log does not need them.
pub const DENY_HEADER: &str = "x-ar-deny-reason";
/// Attempt accounting. P0 counts attempts; token accounting is `ar-tokens` (P1).
pub const USAGE_HEADER: &str = "x-ar-usage";
/// Cache verdict: `hit`, `miss` or `bypass`.
pub const CACHE_HEADER: &str = "x-ar-cache";
/// Kill the cache on both sides for this request: no lookup, no store.
///
/// Value grammar is the reference's strict one — exactly `true`, after ASCII
/// case folding; `1`/`yes`/`on` do not count (the reference matches on the
/// string, not on truthiness, and so does this). The `x-omniroute-*` spelling
/// is the alias a client configured against the reference gateway sends.
pub const NO_CACHE_HEADER: &str = "x-ar-no-cache";
/// [`NO_CACHE_HEADER`], as a client configured against the reference gateway
/// spells it.
pub const NO_CACHE_HEADER_ALIAS: &str = "x-omniroute-no-cache";
/// Kill the cache *write* only: the lookup still happens and can still hit.
///
/// Distinct from [`NO_CACHE_HEADER`] in the reference too — there
/// `no-cache` is the both-sides bypass and `cache-no-store` is the
/// store-side guard, read on the store path only (`semanticCacheManager.ts`,
/// the `store()` refusal ahead of the shared bypass check).
pub const NO_STORE_HEADER: &str = "x-ar-cache-no-store";
/// [`NO_STORE_HEADER`], as a client configured against the reference gateway
/// spells it.
pub const NO_STORE_HEADER_ALIAS: &str = "x-omniroute-cache-no-store";
/// A caller-supplied segment folded into the cache key, on both sides.
///
/// Namespaces entries: two clients naming different segments never see each
/// other's answers, and an absent segment is the shared default. See
/// [`request_key_with`] for what lands in the digest.
pub const CACHE_KEY_HEADER: &str = "x-ar-cache-key";
/// [`CACHE_KEY_HEADER`], as a client configured against the reference gateway
/// spells it.
pub const CACHE_KEY_HEADER_ALIAS: &str = "x-omniroute-cache-key";
/// A caller-requested TTL for the entry this request's answer is stored under.
///
/// The reference's units and heuristic are kept: a value over `100_000` is
/// milliseconds as written, anything else is seconds (`#14484`, which also
/// clamped it — mirrored on the store side, where the policy ceiling wins).
pub const CACHE_TTL_HEADER: &str = "x-ar-cache-ttl";
/// [`CACHE_TTL_HEADER`], as a client configured against the reference gateway
/// spells it.
pub const CACHE_TTL_HEADER_ALIAS: &str = "x-omniroute-cache-ttl";
/// Prompt tokens the upstream reported.
///
/// Counted on non-streaming replies since wave D: the completed body is
/// buffered there, its `usage` object is read, and the figure is priced by the
/// same call that writes the ledger row, so the header and `ar cost-report`
/// cannot drift. Streamed replies stay at `0` — counting them costs SSE
/// chunk parsing in the hot path, which this build has chosen not to spend
/// (see `docs/07-parity-closeout.md`, wave D), and `0` remains the answer
/// when the upstream reported nothing or the reply was not parseable JSON.
pub const TOKENS_IN_HEADER: &str = "x-ar-tokens-in";
/// Completion tokens the upstream reported.
///
/// See [`TOKENS_IN_HEADER`] for which replies carry a count.
pub const TOKENS_OUT_HEADER: &str = "x-ar-tokens-out";
/// What the request cost, in USD with six decimals.
///
/// Six decimals because [`ar_tokens::Usd`] is integer micro-dollars and the
/// ledger prints the same width: a header at a different precision would read
/// as a different amount. Zero on streamed replies, on which the usage count
/// is not read at all — see [`TOKENS_IN_HEADER`].
pub const RESPONSE_COST_HEADER: &str = "x-ar-response-cost";
/// Prompt tokens compression removed before dispatch.
pub const SAVINGS_TOKENS_HEADER: &str = "x-ar-savings-tokens";
/// Completion tokens per second. Absent when the elapsed time is too short to
/// divide by — a `0` would read as instant, and a client dividing by it would
/// report nonsense rather than nothing. Derived from [`TOKENS_OUT_HEADER`], so it
/// is absent on every response until that one carries a count.
pub const TOKENS_PER_SECOND_HEADER: &str = "x-ar-tokens-per-second";
/// Milliseconds spent dispatching, through to building this response.
pub const LATENCY_MS_HEADER: &str = "x-ar-latency-ms";
/// Providers tried before the one that answered.
///
/// Restates [`USAGE_HEADER`]'s `attempts=` for a client that reads only the
/// accounting headers, so the two cannot be read as different counts.
pub const FALLBACK_ATTEMPTS_HEADER: &str = "x-ar-fallback-attempts";
/// The model this request named — the routing id the client sent, not the
/// upstream's spelling, which stays private to the dispatch.
pub const MODEL_HEADER: &str = "x-ar-model";
/// The provider the verdict describes, stamped only when there is one — an
/// absent header reads as "the router answered before any provider did",
/// which is the reference gateway's own conditional behaviour.
pub const PROVIDER_HEADER: &str = "x-ar-provider";
/// This server's own version, so a client can pin a behaviour without a
/// round trip to a health endpoint. The reference stamps its `APP_CONFIG`
/// version on every response the same way.
pub const VERSION_HEADER: &str = "x-ar-version";
/// Machine-readable failure class for agent harnesses.
///
/// `throttled` — every chain leg is cooling; honour `Retry-After`, do not
/// fail over. `quota_exhausted` — a spent allowance; no retry interval
/// helps. `upstream_error` — providers refused or dropped the request;
/// fail over client-side once. `aborted` — the router stopped the attempt
/// itself (deadline, guard). Successes omit the header: an absent class
/// reads as "served", which is the only non-error answer a client needs.
pub const ERROR_CLASS_HEADER: &str = "x-ar-error-class";

/// The version [`VERSION_HEADER`] reports: this crate's, because the header is
/// this crate's product. Workspace members move together, and a split
/// version here would mean exactly the drift the header exists to expose.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Ceiling on the response body the cache will buffer for storage.
///
/// A non-streaming completion is one JSON chunk and is nearly always well under
/// this. A provider that answers a non-streaming request with a multi-megabyte
/// body is relayed anyway — the cap decides only whether the cache *keeps* a
/// copy, never whether the client gets one.
pub const CACHE_MAX_BODY: usize = 1024 * 1024;

/// How long a stream may go without producing a byte before the relay emits a
/// keepalive of its own.
///
/// A client watchdog — Claude Code's, the Anthropic SDK's — resets on any byte
/// and gives up after its own budget. A slow first token is indistinguishable
/// from a dead upstream to such a client, and the client's answer to "dead
/// upstream" is to abort and retry, which on a slow model is a retry loop rather
/// than a wait. 10s is inside every watchdog that exists and long enough that a
/// healthy first token never pays for a frame nobody reads.
///
/// Ponytail: one interval for every dialect. Per-client tuning would need a
/// per-client configuration this crate has no way to key on, and the wrong
/// interval in either direction is a latency cost rather than a correctness one.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);

/// `POST /v1/chat/completions` — OpenAI-compatible, SSE pass-through.
///
/// The path is taken through [`OriginalUri`] rather than by owning the whole
/// `Request`, because the credential matrix reads it — a tokenized-alias URL
/// carries its credential only there — and the body keeps going through axum's
/// own `Bytes` extractor. That is deliberate: the extractor is what turns an
/// oversized request into the 413 the body-limit layer chose, with its own
/// message, and reading the body here would mean re-implementing that refusal
/// from a type that carries no status to forward.
pub async fn chat_completions(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    trace: Option<axum::Extension<crate::app::RequestTraceId>>,
    body: Bytes,
) -> Response {
    handle_chat(
        &state,
        &headers,
        uri.path(),
        body,
        Dialect::OpenAi,
        trace_id(trace),
    )
    .await
}

/// `POST /v1/messages` — Anthropic Messages inbound.
pub async fn messages(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    trace: Option<axum::Extension<crate::app::RequestTraceId>>,
    body: Bytes,
) -> Response {
    handle_chat(
        &state,
        &headers,
        uri.path(),
        body,
        Dialect::Anthropic,
        trace_id(trace),
    )
    .await
}

/// `POST /v1/responses` — OpenAI Responses inbound.
pub async fn responses(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    trace: Option<axum::Extension<crate::app::RequestTraceId>>,
    body: Bytes,
) -> Response {
    handle_chat(
        &state,
        &headers,
        uri.path(),
        body,
        Dialect::Responses,
        trace_id(trace),
    )
    .await
}

/// `POST /api/chat` — Ollama chat inbound.
pub async fn ollama_chat(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    trace: Option<axum::Extension<crate::app::RequestTraceId>>,
    body: Bytes,
) -> Response {
    handle_chat(
        &state,
        &headers,
        uri.path(),
        body,
        Dialect::Ollama,
        trace_id(trace),
    )
    .await
}

pub(crate) fn trace_id(trace: Option<axum::Extension<crate::app::RequestTraceId>>) -> String {
    trace.map_or_else(
        || uuid::Uuid::new_v4().to_string(),
        |axum::Extension(id)| id.0,
    )
}

/// The Responses keepalive: a real `response.in_progress` event.
///
/// Recorded from the reference gateway's own Responses translator, which emits
/// `response.created` then `response.in_progress` with this shape
/// (`open-sse/translator/response/openai-responses.ts:272-285`). The id is a
/// placeholder and the output is empty, which is what "in progress" means on a
/// stream that has produced nothing yet — a client rendering a delta from here
/// would be rendering a token this server invented.
const RESPONSES_IN_PROGRESS: &str = concat!(
    "data: {\"type\":\"response.in_progress\",\"response\":{",
    "\"id\":\"resp_keepalive\",\"object\":\"response\",\"status\":\"in_progress\",",
    "\"output\":[],\"error\":null,\"background\":false}}\n\n"
);

/// The OpenAI chat keepalive: a real, inert `chat.completion.chunk`.
///
/// Recorded from the reference gateway's heartbeat, which picks its frame per
/// client format and answers `openai` with this chunk shape
/// (`open-sse/utils/sseHeartbeat.ts:62-70`,
/// `open-sse/utils/earlyStreamKeepalive.ts:44`).
///
/// The empty `delta` is what keeps it inert: it contributes no `content` and no
/// `role`, so a client that concatenates deltas appends nothing, and
/// `finish_reason: null` means it is never mistaken for a terminated stream.
const OPENAI_KEEPALIVE: &str = concat!(
    "data: {\"id\":\"chatcmpl-keepalive\",\"object\":\"chat.completion.chunk\",",
    "\"created\":0,\"model\":\"keepalive\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":null}]}\n\n"
);

/// The Gemini keepalive: a real `GenerateContentResponse` frame whose only
/// part is an empty `text`.
///
/// Same inert-frame contract as [`OPENAI_KEEPALIVE`] in Google's envelope:
/// an empty text appends nothing to the answer, and the absent `finishReason`
/// keeps the frame from being read as the end of the stream. No `responseId`
/// or `modelVersion` — a keepalive names no upstream, and inventing one would
/// be a claim the stream cannot honour.
const GEMINI_KEEPALIVE: &str = concat!(
    "data: {\"candidates\":[{\"index\":0,",
    "\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"\"}]}}]}\n\n"
);

/// The inbound wire dialect, which decides the keepalive frame and the
/// `Accept`-forces-stream rule.
///
/// One enum rather than a `&str` route because three of the four are only
/// reachable as a match arm: the frames are not interchangeable and a `&str`
/// route parameter would let a call site pass a path that has no frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    /// `POST /v1/chat/completions`.
    OpenAi,
    /// `POST /v1/messages`. Its keepalive is a real `ping` *event*, not a
    /// comment — see [`Dialect::keepalive`].
    Anthropic,
    /// `POST /v1/responses`.
    Responses,
    /// `POST /api/chat`. NDJSON, not SSE: a keepalive would have to be a JSON
    /// line, and inventing one would be inventing a wire format.
    Ollama,
    /// `POST /v1beta/models/{model}:{action}` — Google's `generateContent`.
    ///
    /// The action suffix, not the dialect, decides streaming, so the flag
    /// lives on the canonical request the path parse builds rather than here.
    /// `route()` answers the `/v1beta` prefix because that is the only
    /// constant this dialect has — the model and action are per-request.
    Gemini,
}

impl Dialect {
    /// The path this dialect is served at, which is also the dialect selector
    /// [`to_canonical_for_route`] takes.
    const fn route(self) -> &'static str {
        match self {
            Self::OpenAi => "/v1/chat/completions",
            Self::Anthropic => "/v1/messages",
            Self::Responses => "/v1/responses",
            Self::Ollama => "/api/chat",
            // Not a `to_canonical_for_route` selector — `handle_chat_inner`
            // branches to `gemini_inbound::canonical_for` before that call.
            // The constant exists for the cache-tenant namespace, where every
            // dialect needs one stable word.
            Self::Gemini => "/v1beta",
        }
    }

    /// The frame emitted while the upstream is idle, per dialect.
    ///
    /// The Anthropic arm is the load-bearing one and the reason this is a
    /// function rather than a constant: Anthropic clients reset their first-token
    /// watchdog on a real SSE *event* and ignore SSE comments (`: …`), so a
    /// comment keepalive on `/v1/messages` is invisible to them and the
    /// slow-first-token abort it was meant to prevent still happens. The reference
    /// gateway emits `event: ping` for exactly this reason
    /// (`open-sse/utils/earlyStreamKeepalive.ts:49-54`).
    ///
    /// The Responses arm is a real frame for the same reason: its stream
    /// discriminates on a `type` inside the payload rather than an SSE event name,
    /// so `response.in_progress` is what says "still working" in the vocabulary
    /// its clients already parse
    /// (`open-sse/translator/response/openai-responses.ts:272-285`).
    ///
    /// The OpenAI chat arm is a real chunk, not a comment. A comment is skipped
    /// by every SSE parser by definition, so it survives desync — but a client
    /// that resets a first-token watchdog on *decoded frames* never sees it, and
    /// the slow-first-token abort it was meant to prevent still happens. This is
    /// the arm every OpenAI-compatible client (opencode, omO, oh-my-pi) lands on,
    /// and the reference gateway ships precisely this shape for it
    /// (`open-sse/utils/earlyStreamKeepalive.ts:62-70`), so matching it is what
    /// makes a stream ar holds open look alive to them.
    ///
    /// `delta: {}` is what makes the frame inert: an empty delta has no `content`
    /// and no `role`, so it cannot be concatenated into an answer, and
    /// `finish_reason: null` keeps it from being read as the end of the stream.
    pub(crate) fn keepalive(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("event: ping\ndata: {\"type\":\"ping\"}\n\n"),
            Self::Responses => Some(RESPONSES_IN_PROGRESS),
            Self::OpenAi => Some(OPENAI_KEEPALIVE),
            // A real `GenerateContentResponse` frame, for the same reason the
            // OpenAI arm is a real chunk: an SSE comment is invisible to a
            // client whose first-token watchdog counts decoded frames. The
            // empty `text` part is inert — it appends nothing — and the
            // absent `finishReason` keeps it from reading as the end.
            Self::Gemini => Some(GEMINI_KEEPALIVE),
            Self::Ollama => None,
        }
    }

    /// The frame naming a truncated stream, if the stream was cut off.
    ///
    /// A stream that ends without [`Self::terminator`] is the case where a client
    /// waits forever for a frame that is never coming: the connection closed
    /// cleanly, so no error is visible, and the client's own read blocks until its
    /// watchdog fires. Naming the failure in-band is what turns that wait into a
    /// surfaceable error.
    ///
    /// Per-dialect, for the same reason the keepalive is: a bare `data:` line for
    /// the two OpenAI shapes, a real `event: error` for Anthropic, whose spec
    /// defines one. Never the token, never the upstream body — a truncated relay
    /// has no body to quote and a body it did have could name an account.
    fn stream_error(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some(concat!(
                "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"stream_error\",",
                "\"message\":\"the upstream stream ended before it was complete\"}}\n\n"
            )),
            Self::OpenAi => Some(concat!(
                "data: {\"error\":{\"type\":\"stream_error\",\"code\":\"stream_error\",",
                "\"message\":\"the upstream stream ended before it was complete\"}}\n\n"
            )),
            Self::Responses => Some(concat!(
                "data: {\"type\":\"error\",\"code\":\"stream_error\",",
                "\"message\":\"the upstream stream ended before it was complete\"}\n\n"
            )),
            // Google's own error envelope, as one `data:` frame: the SDKs
            // parse `error.{code,message,status}`, not an OpenAI `type`.
            Self::Gemini => Some(concat!(
                "data: {\"error\":{\"code\":500,",
                "\"message\":\"the upstream stream ended before it was complete\",",
                "\"status\":\"INTERNAL\"}}\n\n"
            )),
            Self::Ollama => None,
        }
    }

    /// The frame naming a failure the server only learned after it had already
    /// committed to `200` and started streaming.
    ///
    /// This is the deferred-headers path: when the commit window arms and the
    /// window closes while the request is still unresolved, the response has
    /// already told the client `200` + `text/event-stream`, and the keepalives
    /// that follow are real bytes the edge is holding the connection open on. A
    /// failure from that point on therefore cannot be a status code — it has to
    /// be a frame.
    ///
    /// The frame carries the same `error` object the JSON path serializes, so a
    /// client that already parses an error from a body sees the same shape here.
    /// `code` is `stream_error`, the one code that means "the story changed after
    /// the headers", which is why it is distinct from `upstream_unavailable`: a
    /// client branching on `code` can tell a request that failed outright from
    /// one whose stream was promised and then withdrawn.
    ///
    /// Ollama's is `None`: NDJSON has no comment and no event frame, and a
    /// deferred failure there would be a bare JSON line a client cannot
    /// distinguish from a partial answer.
    pub(crate) fn deferred_error(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some(concat!(
                "event: error\n",
                "data: {\"type\":\"error\",\"error\":{\"type\":\"stream_error\",",
                "\"code\":\"stream_error\",\"reason\":\"deferred_failure\",",
                "\"message\":\"the request failed after the response had started\"}}\n\n"
            )),
            Self::OpenAi => Some(concat!(
                "data: {\"error\":{\"type\":\"stream_error\",\"code\":\"stream_error\",",
                "\"reason\":\"deferred_failure\",",
                "\"message\":\"the request failed after the response had started\"}}\n\n"
            )),
            Self::Responses => Some(concat!(
                "data: {\"type\":\"error\",\"code\":\"stream_error\",",
                "\"reason\":\"deferred_failure\",",
                "\"message\":\"the request failed after the response had started\"}\n\n"
            )),
            Self::Gemini => Some(concat!(
                "data: {\"error\":{\"code\":500,\"reason\":\"deferred_failure\",",
                "\"message\":\"the request failed after the response had started\",",
                "\"status\":\"INTERNAL\"}}\n\n"
            )),
            Self::Ollama => None,
        }
    }

    /// The frame whose presence in the last relayed chunk means the stream
    /// finished rather than being cut off.
    ///
    /// Ponytail: substring matching on relayed bytes, which is the one place this
    /// module reads upstream content. A real fix is an SSE parser over the same
    /// stream; that is a crate and a dependency, and a false negative here costs
    /// one extra frame a strict client already tolerates.
    ///
    /// `None` means "do not check", for Ollama: its NDJSON stream ends with a
    /// `{"done":true}` object and the relay does not parse it, so asserting on it
    /// would be a guess about a body this crate never inspects.
    fn terminator(self) -> Option<&'static [u8]> {
        match self {
            Self::OpenAi => Some(b"data: [DONE]"),
            Self::Anthropic => Some(b"event: message_stop"),
            Self::Responses => Some(b"response.completed"),
            // Gemini has no fixed terminator frame: the marker is a
            // *string-valued* `finishReason`, which `completion_seen` checks
            // through `finish_reason_seen` rather than a byte substring here.
            Self::Gemini => None,
            Self::Ollama => None,
        }
    }
}

/// The one entry every inbound dialect shares: serves the request, then logs
/// it for the /ui request log when it failed.
pub(crate) async fn handle_chat(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    body: Bytes,
    dialect: Dialect,
    trace_id: String,
) -> Response {
    // `Bytes` clones by refcount; the copy is only parsed on a failure.
    let asked = body.clone();
    let mut seen_key = None;
    let mut lease = None;
    let resp = handle_chat_inner(
        state,
        headers,
        path,
        body,
        dialect,
        &trace_id,
        &mut seen_key,
        &mut lease,
    )
    .await;
    note_failure(state, &resp, seen_key.as_deref(), || model_asked(&asked));
    hold_lease(resp, lease)
}

/// Keeps a lane lease alive for as long as the reply body is.
///
/// The lease is moved into the body stream, so its permit returns when the body
/// is dropped: after the last byte, or when a client disconnects mid-stream and
/// the server drops the body. An error reply holds a lease too, which is harmless:
/// it is short and it is dropped with the body.
pub(crate) fn hold_lease(resp: Response, lease: Option<ar_keys::Lease>) -> Response {
    let Some(lease) = lease else {
        return resp;
    };
    let (parts, body) = resp.into_parts();
    let held = body.into_data_stream().map(move |chunk| {
        // Captured for its `Drop`: the closure owns the lease until the stream does.
        let _lane = &lease;
        chunk
    });
    Response::from_parts(parts, Body::from_stream(held))
}

/// Takes a permit on `lane` for `key`, or returns the reply to send instead.
///
/// `Ok(None)` when lane control is off, so a caller holds nothing and proceeds.
pub(crate) async fn admit(
    state: &AppState,
    lane: ar_keys::Lane,
    key: &str,
) -> Result<Option<ar_keys::Lease>, Box<Response>> {
    let Some(lanes) = state.lanes.as_ref() else {
        return Ok(None);
    };
    lanes
        .acquire(lane, key)
        .await
        .map(Some)
        .map_err(|refused| Box::new(lane_refusal(&refused)))
}

/// The reply for a request the lane controller did not admit.
///
/// `busy` and `queue_full` both mean "come back later", so both are a 429 with
/// the window the controller computed. `shutdown` is a 503: the gateway is going
/// away, and a retry window would be a lie.
pub(crate) fn lane_refusal(err: &ar_keys::AdmitError) -> Response {
    let (status, code) = match err {
        ar_keys::AdmitError::Shutdown | ar_keys::AdmitError::ZeroRpm => {
            (StatusCode::SERVICE_UNAVAILABLE, "shutting_down")
        }
        _ => (StatusCode::TOO_MANY_REQUESTS, "lane_busy"),
    };
    let mut resp = error_because(status, code, err.detail(), &err.to_string());
    if let Some(after) = err.retry_after() {
        stamp(&mut resp, "retry-after", &after.to_string());
    }
    resp
}

/// The `model` a JSON request body asked for, or empty when it names none.
///
/// The failure log reads it only after a failure, so the body is parsed once
/// and only then.
pub(crate) fn model_asked(asked: &[u8]) -> String {
    #[derive(serde::Deserialize)]
    struct Asked {
        model: Option<String>,
    }
    serde_json::from_slice::<Asked>(asked)
        .ok()
        .and_then(|a| a.model)
        .unwrap_or_default()
}

/// Why a failed response failed, in one line, for the /ui request log.
///
/// Rides on the response as an extension so the log never re-reads a body.
#[derive(Clone)]
pub(crate) struct FailNote(pub(crate) String);

/// Writes a failed request to the usage ledger's `failures` table, when a
/// ledger is configured. Auth refusals (401/403) are skipped: they are probes,
/// not routed requests, and would let anyone fill the log.
pub(crate) fn note_failure(
    state: &AppState,
    resp: &Response,
    key_id: Option<&str>,
    model: impl FnOnce() -> String,
) {
    let status = resp.status();
    if status.as_u16() < 400 || matches!(status.as_u16(), 401 | 403) {
        return;
    }
    let Some(ledger) = state.ledger.as_ref() else {
        return;
    };
    // Read only here, on a failure: a successful request never pays for the parse.
    let model = model();
    let why = resp.extensions().get::<FailNote>().map_or_else(
        || status.canonical_reason().unwrap_or("error"),
        |note| note.0.as_str(),
    );
    #[derive(serde::Deserialize)]
    struct DiagnosticHeader {
        provider: String,
        attempted_model: String,
        attempt: u16,
        status: u16,
        classifier_rule: String,
    }
    let header_diagnostic = resp
        .headers()
        .get(ATTEMPT_DIAGNOSTIC_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| serde_json::from_str::<DiagnosticHeader>(value).ok());
    // The decision provider can be the rate-limited target that set an
    // aggregate retry window. When a diagnostic exists, the ledger's provider
    // column names the actual final dispatch instead.
    let provider = header_diagnostic
        .as_ref()
        .map(|row| row.provider.as_str())
        .filter(|provider| !provider.is_empty())
        .or_else(|| {
            resp.headers()
                .get(DECISION_HEADER)
                .and_then(|v| v.to_str().ok())
                .and_then(|d| d.split(';').find_map(|kv| kv.strip_prefix("provider=")))
                .filter(|p| !p.is_empty())
        })
        .unwrap_or("-");
    let diagnostic = match header_diagnostic.as_ref() {
        Some(row) => ar_tokens::FailureDiagnostic {
            attempted_model: &row.attempted_model,
            attempt: row.attempt,
            attempt_status: row.status,
            classifier_rule: &row.classifier_rule,
        },
        None => ar_tokens::FailureDiagnostic::default(),
    };
    if let Err(e) = ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .record_failure_with_diagnostic(ar_tokens::FailureRecord {
            key_id: key_id.unwrap_or("anonymous"),
            provider,
            model: &model,
            status: status.as_u16(),
            error: why,
            created_at: epoch_now(),
            diagnostic,
        })
    {
        // A log write must not turn a failed request into a different failure.
        tracing::warn!(error = %e, "failure log write failed");
    }
}

/// Runs `fut` under the request's own deadline.
///
/// The deadline is an **absolute instant** captured when the request entered
/// the router, and this is the one place it is spent. A relative
/// `tokio::time::timeout` would start a fresh timer here, so the work already
/// done before this point would not count against the client's budget — and
/// worse, the timer would start at the same instant as the attempt loop's own
/// bounds, so the first attempt would consume the whole budget and the
/// timeout would fire before the loop could try its next target.
///
/// `fallback` is the budget to use when the request carries no deadline: the
/// same number the relative timeout would have used.
async fn deadline_timeout<F>(
    deadline: Option<ar_route::Deadline>,
    fallback: Duration,
    fut: F,
) -> Result<F::Output, tokio::time::error::Elapsed>
where
    F: std::future::Future,
{
    // A deadline already spent is a deadline of zero, and `timeout` with a
    // zero budget fires on the first poll rather than waiting — which is what
    // "the budget is gone" means. The future is dropped, so the socket it
    // held is released rather than left running.
    let budget = match deadline {
        Some(deadline) => deadline.remaining().unwrap_or(Duration::ZERO),
        None => fallback,
    };
    tokio::time::timeout(budget, fut).await
}

/// The one chat pipeline, for every inbound dialect.
///
/// Order is the module doc's seven steps, and each is where it is because the
/// next one depends on the previous: the credential is read before the body (a
/// tokenized-alias URL carries its key in the path), the media type before the
/// body is parsed, the translation before the guard so the guard sees canonical
/// turns, the route resolution before the cache so the key covers what is
/// dispatched, and the deadline only around the attempt loop because everything
/// before it is local work that cannot hang on a socket.
#[expect(
    clippy::too_many_arguments,
    reason = "existing chat pipeline inputs plus request trace correlation are distinct"
)]
async fn handle_chat_inner(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    body: Bytes,
    dialect: Dialect,
    trace_id: &str,
    seen_key: &mut Option<String>,
    lease: &mut Option<ar_keys::Lease>,
) -> Response {
    let key_id = match authorize(state, headers, path) {
        Ok(key_id) => key_id,
        Err(reason) => return *reason,
    };
    // Handed back so a failure the wrapper logs names the key that made it.
    seen_key.clone_from(&key_id);
    // The policy layer's 429 arm, before any body work: a key past its
    // requests-per-minute bucket is told when its next token lands and
    // nothing else happens. Checked before the parse because a rate-limited
    // client should not cost the router a translation, and keyed by the
    // credential the gate authenticated — anonymous traffic shares the
    // `default` row, which is what that row is for.
    //
    // The row's `model:` scope is against the model the client asked for, so
    // the model is read off the raw bytes here — before the dialect parse,
    // which is what the "before any body work" rule is about. A row scoped to
    // `model: jev` must not rate-limit a request for `glm-5.3`.
    let policy_key = key_id.as_deref().unwrap_or("anonymous");
    let asked_model = model_asked(&body);
    if let Some(wait) = state.policy.rate_wait(policy_key, &asked_model) {
        let mut resp = error_because(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "rate_limited",
            &format!(
                "this key is past its requests-per-minute ceiling; its next token lands in {wait}s"
            ),
        );
        stamp(&mut resp, "retry-after", &wait.to_string());
        return resp;
    }
    if !state.config.has_provider() {
        return error_because(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_provider",
            "nothing_configured",
            "no provider is configured; `ar doctor` lists what is missing",
        );
    }
    // RFC 9111 §15.5 / the reference gateway's 415 guard: a non-JSON body on a
    // JSON route is a client error at the edge, and letting it through means it
    // reaches provider lookup and comes back as a 400 that reads as a routing
    // problem. Checked after auth so an unauthenticated probe learns nothing
    // about the body's shape.
    if let Some(reason) = require_json(headers) {
        return reason;
    }

    // Lane admission comes after the gate and the format check, so a refused
    // probe and a malformed body never take a permit. The lease is handed out
    // through `lease` and rides with the reply body.
    match admit(state, ar_keys::Lane::Interactive, policy_key).await {
        Ok(granted) => *lease = granted,
        Err(refusal) => return *refusal,
    }

    // A body that is not the dialect this route claims — including a body that
    // is not JSON at all — reaches the translator and comes back as the
    // unparsable-body 400, which is where a client that ignored the 415 lands.
    // Gemini is the exception that proves the rule: its model and stream flag
    // live in the path, so its canonical request is built by the module that
    // owns the split — and its refusals are already Google's error envelope.
    let mut canonical = if matches!(dialect, Dialect::Gemini) {
        match crate::gemini_inbound::canonical_for(path, &body) {
            Ok(c) => c,
            Err((status, reason)) => {
                return crate::gemini_inbound::gemini_error(status, &reason);
            }
        }
    } else {
        match to_canonical_for_route(dialect.route(), &body) {
            Ok(c) => c,
            Err(e) => {
                return error_because(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "unparsable_body",
                    &e,
                );
            }
        }
    };
    // `Accept: text/event-stream` is an opt-in for a client that sends no
    // `stream` field. It is *not* allowed to override an explicit `stream: false`
    // — the body is the client's own statement about what it wants, and the
    // reference gateway's rule is the same
    // (`open-sse/utils/aiSdkCompat.ts:75-146`).
    //
    // Checked on the raw bytes rather than the canonical request, because the
    // canonical request has already collapsed "absent" and "false" into one
    // `false` and the distinction is the whole question.
    // The Gemini action already decided streaming — the body has no `stream`
    // field to declare and `Accept` is not a second opinion the API accepts.
    if accept_forces_stream(headers) && !declares_stream(&body) && !matches!(dialect, Dialect::Gemini)
    {
        canonical.stream = true;
    }
    let (session, session_rejected) =
        session_header(headers, state.config.session_max_len);
    canonical.session = session;

    // Guard before anything can observe the prompt: stage 1 rewrites the bytes,
    // and the rewritten copy is what gets compressed, cached, forwarded and
    // logged downstream.
    let (guarded, guard_verdict) = match guard_body(&canonical.body) {
        Ok(pair) => pair,
        Err(reason) => {
            return error_because(
                StatusCode::BAD_REQUEST,
                "request_rejected",
                "guard_denied",
                &reason,
            )
            .with_guard(GuardVerdict::Deny);
        }
    };
    canonical.body = Bytes::from(guarded);

    let plan = match resolve(state, &canonical) {
        Ok(p) => p,
        Err(RouteReject::UnknownModel(reason)) => {
            return error_because(
                StatusCode::BAD_REQUEST,
                "model_not_found",
                "unknown_model",
                &reason,
            )
            .with_guard(guard_verdict);
        }
    };

    // The request's own budget, attached before anything is dispatched.
    //
    // The model deadline is enforced *around* the attempt loop, so an attempt
    // that may wait longer than the whole budget would consume all of it and
    // the chain would never reach its fallback. The executor reads the
    // remaining budget on each attempt and bounds its start timeout by it,
    // which is what lets a slow first target hand the request to a healthy
    // sibling instead of eating the whole deadline.
    canonical.deadline = Some(ar_route::Deadline::from_now(
        state.config.stream_deadline(canonical.model.as_ref()),
    ));

    // Compression runs after the guard, so a rewrite cannot un-redact anything,
    // and before the cache lookup, so the key covers exactly what is dispatched.
    //
    // Routed through the alias resolver so a client configured against
    // OmniRoute's `x-omniroute-compression` stops being silently ignored:
    // native spelling wins, then the alias, then the combo, and the echo
    // still names the layer that chose, never the wire name that asked.
    let compression = compression_plan_with_alias(
        headers
            .get(COMPRESSION_HEADER)
            .and_then(|v| v.to_str().ok()),
        headers
            .get(COMPRESSION_HEADER_ALIAS)
            .and_then(|v| v.to_str().ok()),
        plan.compression.as_ref().map(std::slice::from_ref),
    );
    let mut savings_tokens = 0;
    if let Some(rewritten) = compress_body(&canonical.body, &compression) {
        // Counted, not estimated: the reference's `X-OmniRoute-Savings-Tokens`
        // is an exact BPE figure, so a client comparing the two gateways sees
        // the same number for the same body. Both counts run on the rewrite
        // branch only — a request compression did not touch pays nothing, and
        // the character-count estimator that used to live here stays in `eval`,
        // where a savings *figure* really is a fidelity metric rather than a
        // counted promise.
        savings_tokens = ar_tokens::count_text(&String::from_utf8_lossy(&canonical.body))
            .saturating_sub(ar_tokens::count_text(&String::from_utf8_lossy(&rewritten)));
        canonical.body = Bytes::from(rewritten);
    }

    // A streaming request cannot be replayed from cache — frames arrive
    // incrementally and the client is already consuming them — so it reports
    // `bypass`, as does a request that said `no-cache`: both are requests the
    // lookup genuinely never happened for. A `cache-no-store` request still
    // looks, and its verdict is whatever the lookup said.
    let cache_control = CacheControl::read(headers);
    let cache = state.cache.clone();
    // K4: the key names the target that will serve the request, not the
    // client-facing alias. A combo retargeted in config keeps its alias, so an
    // alias-keyed entry would replay the old target's reply for its whole TTL.
    let planned_target = plan
        .chain
        .first()
        .map(|target| format!("{}/{}", target.provider.as_str(), target.model));
    let cache_key = if canonical.stream || cache_control.no_cache {
        None
    } else {
        let served = planned_target
            .clone()
            .unwrap_or_else(|| canonical.model.to_string());
        request_key(
            &canonical,
            &served,
            key_id.as_deref().unwrap_or("anonymous"),
            cache_control.key.as_deref(),
            dialect,
        )
    };

    if let (Some(key), Some(cache)) = (cache_key.as_ref(), cache.as_ref())
        && let Some(hit) = cache_hit(cache, key, plan.chain.first(), plan.strategy)
    {
        return hit.with_guard(guard_verdict);
    }

    // The policy layer's 402 arm: the projected cost of what is about to be
    // dispatched, checked against the spend this key already holds in the
    // ledger. After the cache because a hit serves from memory and is never
    // recorded as spend — what the ledger does not bill, the cap does not
    // deny — and before the dispatch, the only point at which refusing the
    // request costs the client nothing. Priced from the chain's first target
    // against the same rows the response path bills from, so the estimate and
    // the eventual bill agree to the row.
    //
    // Both arms read the ledger ONCE. The key-wide ceiling is the total and
    // the per-target ceiling is one row of the same split, so one grouped
    // query answers both — and the per-target arm needs the split for EVERY
    // target in the chain, not just the first, because a model that has spent
    // its own budget must hand the request to a sibling rather than take the
    // whole request down with it.
    let mut plan = plan;
    // The scope key is the model the client asked for — the combo id.
    // `canonical.model` is exactly that at this point: the dialect head's
    // `model`, which a combo id is resolved against and never rewritten.
    let asked = canonical.model.clone();
    if let Some(ledger) = state.ledger.as_ref() {
        // One row, one window. The scope selects the row that applies to this
        // request (`Limits::for_request`), and every arm in that row — the
        // key-wide ceiling and the per-target ceilings — is measured over the
        // row's own window. So there is one breakdown, not two: a second one
        // would compare a figure measured over one window against a ceiling
        // written for another.
        let window = state.policy.spend_window(policy_key, asked.as_ref());
        let since = window.map(|w| epoch_now().saturating_sub(w.as_secs() as i64));
        let breakdown = {
            // Poisoned is the record path's convention too: a ledger that
            // panicked mid-write is a bug to surface, not a ceiling to guess.
            let guard = ledger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.spend_breakdown(policy_key, since)
        };
        let breakdown = match breakdown {
            Ok(breakdown) => breakdown,
            Err(e) => {
                // A ledger that cannot be read cannot evaluate a ceiling, and a
                // cap that fails open is not a cap.
                tracing::warn!(error = %e, "spend ledger could not be read");
                let mut resp = error_because(
                    StatusCode::PAYMENT_REQUIRED,
                    "payment_required",
                    "unauditable",
                    "the spend ledger could not be read, so this key's ceilings cannot be checked",
                );
                stamp(&mut resp, DENY_HEADER, "unauditable");
                return resp.with_guard(guard_verdict);
            }
        };

        // The key-wide arm. The spend compared is the windowed figure when the
        // row names a window, and the cumulative figure otherwise — the same
        // window the per-target arm uses, so the two cannot disagree about
        // which spend is in force.
        //
        // The comparison itself is `ar-tokens`' own, so the refusal the client
        // sees and the one the store's cap produces are the same words.
        //
        // The key-wide arm reads the SCOPED row: this is the arm a `model:`
        // scope governs, so a ceiling written for one combo must neither
        // refuse another combo nor measure this request over a window it does
        // not apply to.
        if let Some(cap) = state.policy.key_cap(policy_key, asked.as_ref()) {
            let spend = if window.is_some() {
                breakdown.windowed
            } else {
                breakdown.total
            };
            let projection = crate::policy::Projection {
                provider: plan.chain.first().map_or("", |t| t.provider.as_str()),
                model: plan.chain.first().map_or("", |t| t.model.as_ref()),
                tokens_in: ar_tokens::count_text(&String::from_utf8_lossy(&canonical.body)),
                tokens_out: declared_output_ceiling(&canonical.body),
                prices: &state.config.prices,
            };
            let verdict = {
                let guard = ledger
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.admit_against(
                    policy_key,
                    &cap,
                    &spend,
                    crate::policy::projected_cost(&projection),
                    projection.tokens_in.saturating_add(projection.tokens_out),
                )
            };
            if let Ok(ar_tokens::Verdict::Deny(reason)) = verdict {
                let mut resp = error_because(
                    reason.status(),
                    "payment_required",
                    reason.code(),
                    &reason.to_string(),
                );
                // The arm that denied, never the amounts: the operator knows
                // their own numbers, and a header log does not need them.
                stamp(&mut resp, DENY_HEADER, reason.code());
                return resp.with_guard(guard_verdict);
            }
        }

        // The per-target arm: a target that has reached its own ceiling is
        // dropped from the chain, and the request continues on a sibling that
        // has budget left. Only a chain with nothing left is refused.
        let (kept, refused) = filter_by_target_budget(
            &state.policy,
            policy_key,
            asked.as_ref(),
            &plan.chain,
            &breakdown,
        );
        if !refused.is_empty() && kept.is_empty() {
            let mut resp = error_because(
                StatusCode::PAYMENT_REQUIRED,
                "payment_required",
                "model_token_cap",
                &target_cap_message(&refused),
            );
            stamp(&mut resp, DENY_HEADER, "model_token_cap");
            return resp.with_guard(guard_verdict);
        }
        plan.chain = kept;
    }

    // Started here so the latency the response reports is the provider's time and
    // not this server's own compression pass — the same span the attempt
    // accounting on `x-ar-decision` describes.
    let dispatched = Instant::now();
    // `fusion` is the one strategy with no chain semantics: every panel member
    // is asked in parallel and the winner is decided over the panel, not down a
    // chain. A judge, when the combo names one, synthesizes the whole panel
    // afterwards, which is a second dispatch over a composed prompt
    // (`fusion.ts::handleFusionChat`).
    if plan.strategy == Strategy::Fusion {
        return fusion_response(
            state,
            &canonical,
            &plan,
            dialect,
            dispatched,
            savings_tokens,
            policy_key,
        )
        .await
        .with_guard(guard_verdict);
    }
    // `pipeline` is the other strategy with no chain semantics: each target is
    // a *stage*, and each stage's answer is the next stage's input. Routing it
    // through the ordinary attempt loop would turn the stages into fallbacks —
    // the second stage would answer the client's question rather than the
    // first stage's — so a `strategy: pipeline` combo silently did something
    // other than what it said. The engine is [`ar_route::dispatch_pipeline`].
    if plan.strategy == Strategy::Pipeline {
        return pipeline_response(state, &canonical, &plan, dialect, dispatched, policy_key)
            .await
            .with_guard(guard_verdict);
    }
    // The commit window: how long a streaming request may wait for its
    // upstream's headers before the server commits to `200` and starts keeping
    // the connection alive itself.
    //
    // `None` — the default — means "wait for the real status however long the
    // deadline says", which is every behaviour that predates the field. It is
    // also the answer for a **non-streaming** request, whose body is one JSON
    // chunk that a keepalive comment would corrupt: there is no way to keep
    // that alive without changing its shape, so the deadline still applies
    // there and the typed 502 it produces today is still the answer.
    //
    // A window is also only meaningful for a dialect that HAS a keepalive
    // frame. Ollama's stream is NDJSON, so a comment would corrupt it too, and
    // a deferred failure there would be a bare JSON line a client cannot
    // distinguish from a partial answer.
    //
    // The window is also clamped to stay strictly under the request deadline.
    // The deadline is an absolute instant set before the attempt loop runs, so
    // a window equal to it races the deadline evenly — and the deadline
    // produces a typed 504, which is the answer the deployment already has.
    // A window LONGER than the deadline can never fire at all. Either way the
    // deferral is wasted, so the window is capped at the deadline less a
    // margin, and an operator who sets a window at or above the deadline gets
    // one that still defers rather than one that is silently inert.
    let deadline_budget = canonical
        .deadline
        .map(|d| {
            d.remaining()
                .unwrap_or(Duration::ZERO)
                .min(state.config.stream_deadline(canonical.model.as_ref()))
        })
        .unwrap_or_else(|| state.config.stream_deadline(canonical.model.as_ref()));
    let commit_window = state.config.deferred_headers.filter(|window| {
        canonical.stream
            && dialect.keepalive().is_some()
            && !deadline_budget.is_zero()
            && *window < deadline_budget
    });

    // The attempt loop, raced against the window.
    //
    // The loop is the thing that produces the upstream's real status, so it
    // cannot be abandoned when the window closes — it is *moved* into the
    // response body, which then relays whatever it produced. A failure that
    // arrives after the commitment is named in-band, because the status that
    // would have carried it has already been sent.
    //
    // The future owns what it borrows. A deferred future outlives this
    // function's stack frame — it runs inside the response body, which the
    // client may still be reading long after the handler has returned — so the
    // canonical request and the chain are cloned into it and the shared state
    // is moved in as the `Arc` it already is. A future that borrowed the
    // handler's locals could not be handed to the body at all.
    let deferred_canonical = canonical.clone();
    let deferred_chain = plan.chain.clone();
    let deferred_resilience = Arc::clone(&state.resilience);
    let deferred_lkgp = Arc::clone(&state.lkgp);
    let deferred_exec = Arc::clone(&state.exec);
    let deferred_max_attempts = plan.max_attempts.unwrap_or(0);
    // A combo's `max_ttft_ms` overrides the first-byte window for its own
    // attempts only: the resilience config is `Copy`, so the override is a
    // local value and the policy every other combo routes under is
    // untouched. `0` means "say nothing", same as an absent field.
    let mut resilience_cfg = state.config.resilience;
    if let Some(ms) = plan.max_ttft_ms.filter(|ms| *ms > 0) {
        // `max_ttft_ms` is the client's patience budget, not a hang licence:
        // the first-byte gate is clamped to FIRST_BYTE_HANG_CAP so a dead-by-
        // hang leg cannot stall the chain for the full TTFT window per attempt.
        resilience_cfg.first_byte_window =
            Duration::from_millis(u64::from(ms)).min(ar_route::FIRST_BYTE_HANG_CAP);
    }
    let deferred_resilience_cfg = resilience_cfg;
    let chain_telemetry = crate::telemetry::start(trace_id, &canonical);
    // The body's own deadline BUDGET, not the request's.
    //
    // `canonical.deadline` is an absolute instant set before the attempt loop
    // ran, so by the time the body starts it is already spent down to whatever
    // the window left. Handing that to the body's own attempt loop would give
    // it a near-zero budget, and `deadline_timeout` treats a spent deadline as
    // zero — which fires on the first poll and drops the future.
    //
    // The deadline itself is built INSIDE the body, not here. `Deadline::from_now`
    // captures `Instant::now()` at the point the expression is evaluated, and
    // this expression runs while the handler is still holding the request —
    // seconds before the HTTP layer polls the body at all. A deadline built here
    // is stale by exactly the time the commitment cost, and `remaining()` gives
    // back less than the model was configured with: a 330 s deadline with a 30 s
    // window hands the body 300 s, which is a budget no operator asked for and
    // one that silently eats into a slow model's own headroom. Passing the
    // BUDGET down and letting the body measure it from its own first poll makes
    // the number on the wire the number the config declares.
    let deferred_budget = state.config.stream_deadline(canonical.model.as_ref());
    let deferred_canonical = {
        let mut c = deferred_canonical;
        c.deadline = None;
        c
    };

    let attempt_fut = ar_route::attempt_loop_observed(
        &canonical,
        &plan.chain,
        state.exec.as_ref(),
        &state.resilience,
        Some(&state.lkgp),
        plan.max_attempts.unwrap_or(0),
        Some(resilience_cfg),
        Some(chain_telemetry.clone()),
    );
    let (commit, pending) = crate::deferred::race_window(
        commit_window,
        Box::pin(deadline_timeout(
            canonical.deadline,
            state.config.stream_deadline(canonical.model.as_ref()),
            attempt_fut,
        )),
    )
    .await;

    // The deferred branch: the window closed with the request unresolved, so
    // the response commits to `200` + `text/event-stream` now and the attempt
    // loop continues in the background.
    if let crate::deferred::Commit::Deferred = commit {
        // The pending future borrowed the handler's locals, so it cannot be
        // moved into the response body. The body therefore runs its own copy
        // of the attempt loop over the owned clones — the same loop, the same
        // chain, the same state, and the request it abandons is dropped when
        // the body is dropped.
        drop(pending);
        chain_telemetry.cancel();
        let first_observation = crate::telemetry::observe(state, &chain_telemetry);
        drop(first_observation);
        let keepalive = dialect.keepalive();
        let deferred_state = state.clone();
        let deferred_trace_id = trace_id.to_owned();
        let deferred_key_id = key_id.clone();
        let deferred_session = canonical.session.as_deref().map(str::to_owned);
        let deferred_combo = canonical.model.clone();
        let (relayed, serving) = deferred_relay(DeferredRelay {
            state: deferred_state,
            trace_id: deferred_trace_id,
            canonical: deferred_canonical,
            chain: deferred_chain,
            exec: deferred_exec,
            resilience: deferred_resilience,
            lkgp: deferred_lkgp,
            max_attempts: deferred_max_attempts,
            resilience_cfg: deferred_resilience_cfg,
            budget: deferred_budget,
        });
        let body = UsageTee {
            inner: relayed,
            scanner: UsageScanner::new(dialect),
            state: state.clone(),
            key_id: deferred_key_id.unwrap_or_else(|| "anonymous".to_owned()),
            serving,
            generation: 0,
            combo: deferred_combo.to_string(),
            session: deferred_session,
            dispatched,
            first_byte: None,
        }
        .map(Ok::<Bytes, std::convert::Infallible>);
        return crate::deferred::deferred_response(dialect, keepalive, body)
            .with_guard(guard_verdict);
    }

    let outcome = match pending {
        Some(pending) => {
            let result = pending.await;
            let observation = crate::telemetry::observe(state, &chain_telemetry);
            (result, observation)
        }
        None => match commit {
            crate::deferred::Commit::Resolved(done) => {
                let observation = crate::telemetry::observe(state, &chain_telemetry);
                (done, observation)
            }
            crate::deferred::Commit::Deferred => {
                unreachable!("the deferred branch returns above")
            }
        },
    };
    let (outcome, chain_observation) = outcome;
    let mut outcome = match outcome {
        // The model-aware deadline is the narrower of the two, so it is the one
        // the client sees: the router-wide layer is set to the widest deadline
        // any model asked for precisely so it cannot pre-empt this.
        Err(_elapsed) => {
            let deadline = state.config.stream_deadline(canonical.model.as_ref());
            let reason = format!(
                "model {:?} produced no response within {}s",
                canonical.model.as_ref(),
                deadline.as_secs()
            );
            return error_because(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "model_deadline",
                &reason,
            )
            .with_guard(guard_verdict);
        }
        Ok(Err(e)) => return route_error(e).with_guard(guard_verdict),
        Ok(Ok(o)) => o,
    };

    // Chain snapshots replace the legacy per-chain metrics calls. The HTTP
    // middleware observation remains separate.
    // Feed the router's per-target load table.
    //
    // The table existed and had a reader, but nothing ever wrote to it on the
    // request path: `reliability` and `latency_inv` were `None` on every
    // request, so every candidate scored the neutral pair and `p2c` — whose
    // whole claim is that it picks the *healthier* of two choices — degenerated
    // into `random`.
    //
    // The two numbers are now observed from what the request actually
    // measured: whether it succeeded, and how long it took.
    observe_target_outcome(&outcome, &plan.chain, dispatched.elapsed());
    // Pin only on success, and only when the client actually sent a session
    // key — an empty-string key would collapse every anonymous client onto one
    // provider.
    if let (Some(s), Some(p), true) = (
        canonical.session.as_deref(),
        outcome.provider(),
        matches!(outcome, AttemptOutcome::Succeeded { .. }),
    ) {
        state.lkgp.record(s, p);
    }

    // The cache verdict is the real one: a stream genuinely never looked, and
    // a non-stream request that got this far genuinely missed. The old code wrote
    // `bypass` unconditionally, which reads on the client as "the cache is off"
    // on a server that had no cache at all.
    let cache_state = if canonical.stream || cache_control.no_cache {
        CacheState::Bypass
    } else {
        CacheState::Miss
    };

    // A non-streaming reply is buffered here and only here: the usage ledger
    // and the accounting headers need the whole body to read `usage`, and the
    // pieces the response carries report what that buffer held. A streamed
    // request relays untouched and its usage headers stay at zero — the count
    // is not knowable before the first byte goes out — but its usage is no
    // longer lost: `account_stream` wraps the relay so the ledger records
    // whatever the dialect's final frames carried. See `docs/07` (wave D) for
    // the split this half closes.
    let source = reframe_source(state, outcome.provider(), dialect, canonical.stream);
    let (meta, serving) = if canonical.stream {
        if let Some(source) = source {
            reframe_stream(
                &mut outcome,
                dialect,
                &canonical.model,
                source,
                &canonical.tool_namespaces,
            );
        }
        let serving = account_stream(
            &mut outcome,
            state,
            dialect,
            key_id.as_deref(),
            &canonical.model,
            canonical.session.as_deref(),
            dispatched,
            &chain_observation,
        );
        (
            ResponseMeta::default()
                .with_latency(dispatched.elapsed())
                .with_savings_tokens(savings_tokens),
            serving,
        )
    } else {
        (
            buffer_for_accounting(
                state,
                &mut outcome,
                ReplyShape {
                    dialect,
                    source,
                    namespaces: &canonical.tool_namespaces,
                },
                &Accounted {
                    key_id: key_id.as_deref(),
                    combo: &canonical.model,
                    session: canonical.session.as_deref(),
                    observation: &chain_observation,
                },
                dispatched.elapsed(),
                savings_tokens,
            )
            .await,
            None,
        )
    };

    let continuation = continuation_for(ContinuationInput {
        state,
        plan: &plan,
        served: outcome.provider(),
        dialect,
        stream: canonical.stream,
        body: &canonical.body,
        requested_model: &canonical.model,
        trace_id,
        serving,
    });
    decorate(
        outcome,
        state.resilience.clone(),
        canonical.stream,
        dialect,
        plan.strategy,
        Stages {
            continuation,
            failures: FailureSink {
                ledger: state.ledger.clone(),
                key_id: key_id.clone().unwrap_or_else(|| "anonymous".to_owned()),
            },
            compression: compression_echo(&compression),
            cache_state,
            cache_key,
            planned_target,
            cache,
            model: canonical.model.clone(),
            cache_control,
            meta,
            session_rejected,
        },
        &plan.chain,
    )
    .with_guard(guard_verdict)
}

struct DeferredRelay {
    state: AppState,
    trace_id: String,
    canonical: CanonicalRequest,
    chain: Vec<ChainTarget>,
    exec: Arc<dyn ArExec>,
    resilience: Arc<Resilience>,
    lkgp: Arc<ar_route::LkgpPins>,
    max_attempts: usize,
    resilience_cfg: ar_route::AttemptResilience,
    budget: Duration,
}

/// Runs the deferred body's initial attempt and optional empty-stream re-ask.
/// Returns the relay and the attribution its outer usage tee must share.
fn deferred_relay(input: DeferredRelay) -> (ChunkStream, ServingAttribution) {
    let DeferredRelay {
        state: deferred_state,
        trace_id: deferred_trace_id,
        canonical: deferred_canonical,
        chain: deferred_chain,
        exec: deferred_exec,
        resilience: deferred_resilience,
        lkgp: deferred_lkgp,
        max_attempts: deferred_max_attempts,
        resilience_cfg: deferred_resilience_cfg,
        budget: deferred_budget,
    } = input;
    let serving = ServingAttribution::pending();
    let body_serving = serving.clone();
    let relayed = async_stream::stream! {
        // The body's deadline is measured from HERE — the body's first
        // poll, which is the moment the body actually starts running — not
        // from the handler. `Deadline::from_now` captures `Instant::now()`
        // where it is written, and the HTTP layer polls this stream only
        // after the handler has returned and the commitment has been
        // flushed, so a deadline written in the handler is already spent
        // by the time it is honoured.
        let mut body_canonical = deferred_canonical.clone();
        body_canonical.deadline = Some(ar_route::Deadline::from_now(deferred_budget));
        let body_telemetry = crate::telemetry::start(&deferred_trace_id, &body_canonical);
        let body_observer = crate::telemetry::ObserveOnDrop::new(
            &deferred_state,
            body_telemetry.clone(),
        );
        let outcome = deadline_timeout(
            body_canonical.deadline,
            deferred_budget,
            ar_route::attempt_loop_observed(
                &body_canonical,
                &deferred_chain,
                deferred_exec.as_ref(),
                deferred_resilience.as_ref(),
                Some(deferred_lkgp.as_ref()),
                deferred_max_attempts,
                Some(deferred_resilience_cfg),
                Some(body_telemetry.clone()),
            ),
        )
        .await;
        let body_observation = body_observer.observe();
        // A success relays its chunks. Anything else — a deadline, a
        // routing error, or a failover the chain exhausted — produced no
        // outcome to relay, so there is nothing to name: the deferred
        // frame says the request failed, which is the truth.
        if let Ok(Ok(AttemptOutcome::Succeeded {
            provider,
            model,
            attempts,
            upstream,
            ..
        })) = outcome {
            body_serving.replace(&provider, &model, attempts, body_observation);
            let mut stream = upstream.stream;
            // AR-8 (OmniRoute `truncatedStreamFailover.ts`): count the
            // answer frames as they cross. A stream that closes having
            // delivered *nothing* is a dead attempt wearing a 200 — the
            // headers are already committed, so the only honest recovery
            // left is to re-ask the chain for the remaining targets and
            // relay whichever member answers. A stream that delivered
            // real content is left untouched: a partial answer still beats
            // a re-spend of the prompt, and the cut itself was already
            // charged to the breaker by `settle_stream` on drop.
            let mut delivered = 0u64;
            // ROUTE-17: upstream error frames — and the end sentinels that
            // would close the reply on them — are not delivered chunks.
            // Held back while nothing real has crossed, they let the
            // delivered == 0 re-ask below fire instead of the client
            // reading the upstream's refusal (or an empty `[DONE]`) as the
            // stream's content. If a counted chunk does arrive the held
            // prefix flushes in order; if the stream ends silent the held
            // bytes are the dead stream's own tidy end.
            let mut held: Vec<u8> = Vec::new();
            while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
                if delivered == 0
                    && (chunk_is_error_only(&chunk) || chunk_is_done_only(&chunk))
                {
                    held.extend_from_slice(&chunk);
                    continue;
                }
                if !held.is_empty() {
                    yield Bytes::from(std::mem::take(&mut held));
                }
                delivered += 1;
                yield chunk;
            }
            if delivered == 0 && deferred_resilience_cfg.cooldown_wait {
                // Re-ask: a fresh sweep over the same chain, bounded by the
                // body's own deadline. The first member's key/model is now
                // cooling (the empty stream charged it), so the re-ask
                // skips it and reaches a healthy sibling.
                let mut reask_canonical = deferred_canonical.clone();
                reask_canonical.deadline =
                    body_canonical.deadline.map(|_| ar_route::Deadline::from_now(deferred_budget));
                let reask_telemetry = crate::telemetry::start(&deferred_trace_id, &reask_canonical);
                let reask_observer = crate::telemetry::ObserveOnDrop::new(
                    &deferred_state,
                    reask_telemetry.clone(),
                );
                let reask = deadline_timeout(
                    reask_canonical.deadline,
                    deferred_budget,
                    ar_route::attempt_loop_observed(
                        &reask_canonical,
                        &deferred_chain,
                        deferred_exec.as_ref(),
                        deferred_resilience.as_ref(),
                        Some(deferred_lkgp.as_ref()),
                        deferred_max_attempts,
                        Some(deferred_resilience_cfg),
                        Some(reask_telemetry),
                    ),
                )
                .await;
                let reask_observation = reask_observer.observe();
                if let Ok(Ok(AttemptOutcome::Succeeded {
                    provider,
                    model,
                    attempts,
                    upstream,
                    ..
                })) = reask {
                    body_serving.replace(&provider, &model, attempts, reask_observation);
                    // The dead stream's held error/end bytes drop here: its
                    // `[DONE]` ahead of the sibling's frames would close the
                    // reply before the healed answer arrived (the StreamTail
                    // rule). A re-ask that produced nothing falls through to
                    // the release below.
                    let mut stream = upstream.stream;
                    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
                        yield chunk;
                    }
                } else if !held.is_empty() {
                    yield Bytes::from(held);
                }
            } else if !held.is_empty() {
                // No re-ask configured (or nothing was withheld): the held
                // bytes are the stream's own end — release them so the
                // client sees the tidy close it would have seen unhealed.
                yield Bytes::from(held);
            }
        }
    };
    (Box::pin(relayed), serving)
}

/// What one served request is accounted against.
///
/// The names the request itself carries, gathered so the accounting path does
/// not pass positional strings a caller can transpose. The `combo` is the
/// name the CLIENT asked for; the serving target's own model comes from the
/// attempt outcome, because it is what ANSWERED and the two are different
/// facts — two combos sharing a target are exactly the case where confusing
/// them would double-count a spend.
struct Accounted<'a> {
    /// The key the gate verified, or `None` for an anonymous request.
    key_id: Option<&'a str>,
    /// The combo the client asked for.
    combo: &'a str,
    /// The conversation this request belongs to, when the client named one.
    ///
    /// `None` for a client that sends no `x-ar-session`: the prefix table is
    /// then never written and `cache-optimized` keeps its affinity fallback.
    session: Option<&'a str>,
    /// Terminal chain correlation and work-metric decision.
    observation: &'a crate::telemetry::ChainObservation,
}

/// The reply's shape: the dialect the client reads, the wire the upstream
/// spoke, and the namespaces the request's tools were grouped under.
///
/// These three travel together because they are one decision — how the reply
/// is re-spelled — and bundling them keeps the call sites readable and the
/// argument count down.
#[derive(Clone, Copy)]
struct ReplyShape<'a> {
    /// The dialect the client reads the reply in.
    dialect: Dialect,
    /// The wire the upstream spoke, when the reply has to be re-spelled.
    source: Option<ar_registry::WireFormat>,
    /// The namespaces the request's tool declarations were grouped under, so a
    /// tool call can be handed back with the namespace the client resolves it
    /// by.
    namespaces: &'a ar_translate::ToolNamespaces,
}

/// Drains a non-streaming reply now that its usage can be counted, records it,
/// and hands back the accounting figures — while the streamed arm keeps
/// relaying untouched frames.
///
/// Buffering here, rather than in [`decorate`], is what keeps the streamed path
/// paying nothing: it is the one place the bytes exist before the relay arms
/// take them. Once drained, the upstream is rebuilt as a one-chunk stream of
/// the exact same bytes, so what the client receives is byte-identical to the
/// baseline that streamed it straight through; the RAM the buffer peaks at is
/// the reply's own size, held once, instead of that size crossing twice.
///
/// The recorded figure is the upstream's own `usage` map (Ollama's
/// `prompt_eval_count`/`eval_count` live at the root, so the root is the usage
/// object for it), priced against the same [`ar_tokens::PricingTable`] the
/// config resolved: the headers and the ledger cannot drift, because one
/// [`ResponseMeta::from_upstream`] call computes both.
async fn buffer_for_accounting(
    state: &AppState,
    outcome: &mut AttemptOutcome,
    shape: ReplyShape<'_>,
    accounted: &Accounted<'_>,
    elapsed: Duration,
    savings_tokens: u32,
) -> ResponseMeta {
    let ReplyShape {
        dialect,
        source,
        namespaces,
    } = shape;
    let defaults = || {
        ResponseMeta::default()
            .with_latency(elapsed)
            .with_savings_tokens(savings_tokens)
    };
    // Only a 2xx that completed is counted. A failover's last upstream failure
    // has nothing spent against it, and an abort has no body to read: zero is
    // the honest figure in both.
    // Before the destructure below, which holds the outcome's borrow.
    let attempts = outcome.attempts();
    let AttemptOutcome::Succeeded {
        upstream,
        provider,
        model,
        ..
    } = outcome
    else {
        return defaults();
    };
    // The serving target's own model, not the client's combo spelling: the
    // ledger row and its pricing lookup describe what the provider answered.
    let model = model.clone();

    let mut buffered = Vec::new();
    while let Some(chunk) = upstream.stream.next().await {
        buffered.extend_from_slice(&chunk);
    }
    let body = Bytes::from(buffered);
    // A reply the client reads in its own dialect is counted off the OpenAI body
    // it was rendered from: the usage keys are the same, and that is the shape
    // `read_and_record` is told to read.
    let client = source.and_then(|source| reframed_body(dialect, source, &body, namespaces));
    let counted = if client.is_some() {
        Dialect::OpenAi
    } else {
        dialect
    };
    let meta = read_and_record(
        state,
        accounted.key_id,
        provider.as_str(),
        &model,
        accounted.combo,
        counted,
        &body,
        attempts,
        elapsed,
        accounted.session,
        accounted.observation,
    );
    // `Bytes::clone` is a refcount bump, not a copy (zero-copy bodies, ch.2).
    let relayed = client.unwrap_or_else(|| body.clone());
    upstream.stream = Box::pin(futures::stream::once(async move { relayed }));

    let Some(meta) = meta else {
        // Unparseable replies (relay of a provider's HTML error page, say)
        // have no usage to count; the headers keep their zeros on purpose.
        return defaults();
    };
    meta.with_savings_tokens(savings_tokens)
}

/// The price/latency class a completed request falls into.
///
/// Derived from the cost that was actually computed rather than from the model
/// name: a label derived from a name is unbounded cardinality, which is the one
/// thing the metrics cardinality cap exists to prevent.
fn price_family(meta: &ar_tokens::ResponseMeta) -> ar_obs::Family {
    if !meta.cost().priced {
        // No pricing row: the request still happened, and saying "unpriced" is
        // more useful to an operator than bucketing it by a zero cost.
        return ar_obs::Family::Unpriced;
    }
    match meta.cost().usd.micros {
        1..=1_000 => ar_obs::Family::Balanced,
        0 => ar_obs::Family::Economy,
        _ => ar_obs::Family::Frontier,
    }
}

/// Unix seconds now, for the ledger row's `created_at`.
///
/// Clock skew degrades to a zero timestamp rather than a panic: a row with no
/// timestamp is an accounting nuisance, an accounting panic is an outage.
pub(crate) fn epoch_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        // before-epoch clocks are deeply strange but not a reason to refuse a
        // completion that already happened
        .unwrap_or(0)
}

/// The prompt-prefix length one reply's usage says was already cached.
///
/// Two spellings of the same count: Anthropic's `cache_read_input_tokens` on
/// the message frames (which [`UsageScanner`] keeps, so the streamed arm reads
/// this key too) and OpenAI's nested `prompt_tokens_details.cached_tokens`.
/// Both are absent for a reply that cached nothing, which is the answer
/// [`PrefixPins::record`] treats as "no signal" rather than as a zero.
fn cached_prefix_of(usage: &serde_json::Value) -> u32 {
    fn finite(value: Option<&serde_json::Value>) -> u32 {
        value
            .and_then(serde_json::Value::as_f64)
            .filter(|n| n.is_finite() && *n > 0.0)
            .map_or(0, |n| n.min(f64::from(u32::MAX)) as u32)
    }
    let anthropic = finite(usage.get("cache_read_input_tokens"));
    let openai = finite(
        usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens")),
    );
    anthropic.max(openai)
}

/// Reads the upstream's accounting out of a completed body and, when a ledger
/// is configured, writes it. Returns `None` when the body is not parseable
/// JSON — that relay is the error path's own upstream message, which has no
/// usage to count and no right to be recounted from.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a distinct accounting field; a struct would only move them"
)]
fn read_and_record(
    state: &AppState,
    key_id: Option<&str>,
    provider: &str,
    model: &str,
    combo: &str,
    dialect: Dialect,
    body: &[u8],
    attempts: u16,
    elapsed: Duration,
    session: Option<&str>,
    observation: &crate::telemetry::ChainObservation,
) -> Option<ResponseMeta> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let usage: &serde_json::Value = if matches!(dialect, Dialect::Ollama) {
        // Ollama's count fields live at the body's root
        // (`prompt_eval_count`, `eval_count`); every other dialect nests them
        // under `usage`, falling back to the root so a flat reply still counts.
        &value
    } else {
        value.get("usage").unwrap_or(&value)
    };
    let pricing = &state.config.prices;
    // The count `cache-optimized` ranks on, written where the usage is read: a
    // reply reports it once and never again, so the second turn of the
    // conversation has to find it here or not at all.
    if let Some(session) = session {
        let cached = cached_prefix_of(usage);
        if cached > 0 {
            state
                .prefixes
                .record(session, &ProviderId::new(provider), model, cached);
        }
    }
    // The trace and audit rows are written here, so the latency has to be on
    // the meta before `record_obs` reads it, not added to the return value.
    let meta = ResponseMeta::from_upstream(pricing, provider, model, usage).with_latency(elapsed);
    // The observability half. Buffered replies pass here; streamed ones reach
    // the same observation through `UsageTee::observe` on the last poll, so
    // neither arm is counted twice and neither is missed.
    state.metrics.work.observe(&ar_obs::Request {
        provider,
        // The price/latency class of the model that served the request. Derived
        // from the pricing table rather than the model name so an operator's
        // naming cannot inflate the label set.
        family: price_family(&meta),
        decision: observation.decision.unwrap_or(ar_obs::Decision::Primary),
        cache: ar_obs::Cache::Miss,
        queue: ar_obs::Queue::Direct,
        queue_pos: 0,
        attempts,
        tokens_in: u64::from(meta.tokens_in()),
        tokens_out: u64::from(meta.tokens_out()),
        cost_micros: meta.cost().usd.micros,
        duration_us: meta.latency_ms().saturating_mul(1_000),
        queue_wait_us: 0,
    });
    if let Some(ledger) = state.ledger.as_ref() {
        let who = ar_tokens::Who {
            key_id: key_id.unwrap_or("anonymous"),
            provider,
            model,
            combo,
        };
        let duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let result = record_usage(
            ledger,
            &who,
            usage,
            pricing,
            duration_ms,
            0,
            observation.serving.as_ref(),
        );
        if let Err(error) = result {
            // Accounting gaps are operator-visible, never a client failure.
            tracing::warn!(%error, "usage ledger write failed");
        }
    }
    record_obs(state, key_id, provider, model, &meta, attempts);
    Some(meta)
}

/// Writes the observability write path's half of one served request.
///
/// The trace line carries the full figure — provider, model, tokens, cost,
/// attempts, latency — because a `String` will hold it. The audit row carries
/// only what `ar_keys::AuditLine` can: a key id, two bounded enums and a
/// `&'static str`, so the row is the same width on disk whatever a provider
/// answers. That split is the crate's own design (`ar-obs/src/lib.rs`), not a
/// narrowing imposed here: the bounded row is what a reviewer can read without
/// trusting the trace.
fn record_obs(
    state: &AppState,
    key_id: Option<&str>,
    provider: &str,
    model: &str,
    meta: &ResponseMeta,
    attempts: u16,
) {
    let Some(obs) = state.obs.as_ref() else {
        return;
    };
    let line = format!(
        r#"{{"provider":{},"model":{},"tokens_in":{},"tokens_out":{},"cost_micros":{},"attempts":{attempts},"latency_ms":{}}}"#,
        serde_json::Value::from(provider),
        serde_json::Value::from(model),
        meta.tokens_in(),
        meta.tokens_out(),
        meta.cost().usd.micros,
        meta.latency_ms(),
    );
    // D11: the trace line is operator-facing but still outbound — run it
    // through the scrubber so a credential quoted into provider/model text
    // cannot land in the obs store.
    let line = state.scrubber.scrub(&line);
    let audit = ar_keys::AuditLine {
        at: epoch_now(),
        key_id: Strng::from(key_id.unwrap_or("anonymous")),
        action: ar_keys::Action::Admit,
        outcome: ar_keys::Outcome::Ok,
        // `Admit` is the action `ar-keys`' own lane controller records
        // (`admit.rs:621`), so this row joins the same vocabulary rather than
        // inventing a second action for "a request was routed".
        detail: "routed",
    };
    if let Err(e) = obs.record(line.as_ref(), &audit) {
        tracing::warn!(error = %e, "audit row not written");
    }
}

/// A line kept for accounting is capped at this many bytes: usage frames are
/// tiny, and a line bigger than this is payload, not bookkeeping.
///
/// The cap bounds the scanner's own buffer, never the relay: an upstream's
/// bytes reach the client whatever their size.
const USAGE_FRAME_CAP: usize = 64 * 1024;

/// Reads a streamed reply's usage out of the bytes as they arrive.
///
/// The scanner is frame-aware rather than chunk-aware: HTTP chunked encoding
/// splits wherever the upstream's writer's buffer boundary falls, and
/// `reqwest`'s body stream yields at network-chunk boundaries rather than at
/// SSE-event boundaries, so one `data:` line can arrive in two pieces. The
/// scanner carries the partial line over to the next chunk and reads the line
/// once it is complete.
///
/// It keeps the LAST usage-bearing frame rather than the last frames: a
/// provider that sends its usage frame before a terminator and a trailing
/// keepalive would otherwise have the usage evicted before the stream ended.
///
/// The buffer is bounded by [`USAGE_FRAME_CAP`]: a line over the cap is
/// dropped rather than held, so a hostile upstream cannot grow the scanner
/// without limit. The drop ends at that line's own newline, so the line after
/// it is read as a line of its own. What the client receives never depends on
/// what the scanner kept — the relay is the upstream's bytes either way.
///
/// Each dialect's counts ride on a different shape, and the scanner reads
/// exactly those: OpenAI's `usage` on the chunk that carries one, Anthropic's
/// `message_start` (the input) composed with a later `message_delta` (the
/// output), Responses' `response.completed` or `response.incomplete` (the
/// two terminal events), and Ollama's root-level counts on its `done:true`
/// line. A shape that never arrives yields no usage: the scanner reports
/// nothing rather than a count it did not read.
///
/// The cost of frame-awareness is a JSON parse per data line, on the frame
/// path. The old two-frame tail deferred its parsing to the end of the
/// stream but could only see the last two chunks, which is exactly where the
/// missing usage came from.
struct UsageScanner {
    /// Which usage shape to read.
    dialect: Dialect,
    /// The bytes of the line being assembled, carried across chunks.
    pending: Vec<u8>,
    /// Whether the current line overflowed the cap and is being dropped.
    ///
    /// Set while the oversized line's remainder is still arriving: its bytes
    /// are skipped until its newline ends it, so the scanner resynchronises
    /// on the next line instead of holding the rest of an endless line.
    dropping: bool,
    /// Anthropic's `message_start` usage — the input counts.
    head: Option<serde_json::Value>,
    /// The last usage-bearing frame seen, per dialect.
    usage: Option<serde_json::Value>,
}

impl UsageScanner {
    /// A scanner for one dialect's usage shape.
    fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            pending: Vec::new(),
            dropping: false,
            head: None,
            usage: None,
        }
    }

    /// Clears one upstream's frames when a replacement stream takes over.
    fn reset(&mut self) {
        self.pending.clear();
        self.dropping = false;
        self.head = None;
        self.usage = None;
    }

    /// Reads the chunk's bytes, keeping what the dialect's usage shape needs.
    ///
    /// The line buffer is bounded by [`USAGE_FRAME_CAP`]: a line over the cap
    /// is dropped, and the scanner resumes with the next line rather than
    /// holding the rest of the upstream's endless one.
    fn feed(&mut self, chunk: &[u8]) {
        let mut rest = chunk;
        while let Some(index) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, remainder) = rest.split_at(index);
            rest = &remainder[1..];
            if self.dropping {
                // The oversized line ends here: resume with the next one.
                self.dropping = false;
                self.pending.clear();
                continue;
            }
            if self.pending.len().saturating_add(line.len()) > USAGE_FRAME_CAP {
                // This line is over the cap and this newline is its own, so
                // the drop ends HERE: the next line is a line of its own and
                // is scanned as one. Setting the dropping flag here instead
                // would swallow the line after this one, and a usage frame
                // that happened to follow an oversized line would go with it.
                self.pending.clear();
                continue;
            }
            self.pending.extend_from_slice(line);
            let complete = std::mem::take(&mut self.pending);
            self.scan_line(&complete);
            // The allocation is kept for the next line: a stream is mostly
            // lines of the same size, and a fresh allocation per line would
            // make the scanner the stream's allocator.
            self.pending = complete;
            self.pending.clear();
        }
        if self.dropping {
            return;
        }
        if self.pending.len().saturating_add(rest.len()) > USAGE_FRAME_CAP {
            self.pending.clear();
            self.dropping = true;
            return;
        }
        self.pending.extend_from_slice(rest);
    }

    /// Reads the trailing partial line, if any, as a complete one.
    ///
    /// A stream may end without a final newline; such a line is complete in
    /// every other sense, and dropping it would lose a usage frame the
    /// upstream did send.
    fn finish(&mut self) {
        if self.dropping {
            self.dropping = false;
            self.pending.clear();
            return;
        }
        if self.pending.is_empty() {
            return;
        }
        let complete = std::mem::take(&mut self.pending);
        self.scan_line(&complete);
        self.pending = complete;
        self.pending.clear();
    }

    /// The usage this stream carried, per dialect.
    ///
    /// `None` when the dialect's usage shape never appeared: an OpenAI
    /// stream without `stream_options.include_usage` carries no counts
    /// in-band at all, and the honest answer is none, not an estimate.
    fn usage(&self) -> Option<serde_json::Value> {
        match self.dialect {
            Dialect::Anthropic => {
                let head = self.head.as_ref()?;
                let Some(output) = self.usage.as_ref() else {
                    // No `message_delta` arrived, but the start frame's input
                    // count is a count the upstream did send. It is recorded
                    // alone rather than thrown away: a stream cut before its
                    // last event still consumed its prompt.
                    return head.get("input_tokens").map(|_| head.clone());
                };
                // The delta names the input count too when a re-framed stream
                // has it: its `message_start` cannot know it yet.
                Some(serde_json::json!({
                    "input_tokens": output
                        .get("input_tokens")
                        .or_else(|| head.get("input_tokens"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    "cache_read_input_tokens": head.get("cache_read_input_tokens").cloned().unwrap_or(serde_json::Value::Null),
                    "cache_creation_input_tokens": head.get("cache_creation_input_tokens").cloned().unwrap_or(serde_json::Value::Null),
                    "output_tokens": output.get("output_tokens").cloned().unwrap_or(serde_json::Value::Null),
                }))
            }
            _ => self.usage.clone(),
        }
    }

    /// Reads one complete line, keeping it if the dialect's usage rides it.
    fn scan_line(&mut self, line: &[u8]) {
        match self.dialect {
            Dialect::OpenAi => {
                let Some(frame) = data_json(line) else {
                    return;
                };
                if let Some(usage) = frame.get("usage").filter(|usage| usage.is_object()) {
                    self.usage = Some(usage.clone());
                }
            }
            Dialect::Anthropic => {
                let Some(frame) = data_json(line) else {
                    return;
                };
                match frame.get("type").and_then(serde_json::Value::as_str) {
                    Some("message_start") => {
                        // The FIRST start frame's counts: a later one would
                        // re-send the opening, not report new counts.
                        if self.head.is_none() {
                            self.head = frame.pointer("/message/usage").cloned();
                        }
                    }
                    Some("message_delta") => {
                        if let Some(usage) = frame.get("usage") {
                            self.usage = Some(usage.clone());
                        }
                    }
                    _ => {}
                }
            }
            Dialect::Responses => {
                let Some(frame) = data_json(line) else {
                    return;
                };
                // Both terminal events carry the usage: `response.completed`
                // for a reply that ran to its end, `response.incomplete` for
                // one the model's length limit cut short. The counts of a
                // truncated reply are still the counts of a served reply, so
                // reading only the completed one left the ledger blank for
                // every reply that hit the limit.
                let terminal = matches!(
                    frame.get("type").and_then(serde_json::Value::as_str),
                    Some("response.completed") | Some("response.incomplete")
                );
                if terminal && let Some(usage) = frame.pointer("/response/usage") {
                    self.usage = Some(usage.clone());
                }
            }
            Dialect::Ollama => {
                let Some(frame) = json_line(line) else {
                    return;
                };
                if frame.get("done").and_then(serde_json::Value::as_bool) == Some(true) {
                    // Ollama's counts live at the frame's root, outside any
                    // `usage` map, so the frame itself is the usage.
                    self.usage = Some(frame);
                }
            }
            Dialect::Gemini => {
                let Some(frame) = data_json(line) else {
                    return;
                };
                // `usageMetadata` rides the terminal `GenerateContentResponse`
                // (and any earlier frame that happens to carry it); re-spelled
                // into the OpenAI keys `NormalizedUsage` and `cached_prefix_of`
                // already read, so accounting needs no Gemini branch of its own.
                if let Some(metadata) = frame.get("usageMetadata") {
                    self.usage = Some(gemini_usage(metadata));
                }
            }
        }
    }
}

/// A Gemini `usageMetadata` object in the OpenAI `usage` spelling.
///
/// The three headline counts map by name — the same mapping
/// `gemini_response_to_openai` applies on the whole-reply path, so a streamed
/// and a buffered Gemini reply bill identically. `cachedContentTokenCount`
/// lands under `prompt_tokens_details.cached_tokens`, the key
/// [`cached_prefix_of`] reads for the prefix-pin signal.
fn gemini_usage(metadata: &serde_json::Value) -> serde_json::Value {
    let count = |key: &str| {
        metadata
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    serde_json::json!({
        "prompt_tokens": count("promptTokenCount"),
        "completion_tokens": count("candidatesTokenCount"),
        "total_tokens": count("totalTokenCount"),
        "prompt_tokens_details": { "cached_tokens": count("cachedContentTokenCount") },
    })
}

/// The JSON payload of a `data:` line — the SSE shape every dialect but
/// Ollama uses.
///
/// The prefix is matched loosely: the SSE grammar writes `data: ` with one
/// space, but implementations ship `data:` with no space and with several, and
/// a usage frame behind a variant spelling is still a usage frame. The
/// payload's own leading whitespace is trimmed either way.
fn data_json(line: &[u8]) -> Option<serde_json::Value> {
    const PREFIX: &[u8] = b"data:";
    let payload = if line.len() >= PREFIX.len() && line[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
    {
        // The prefix's case is not fixed by every SSE implementation, and a
        // usage frame that arrives as `Data:` is still a usage frame.
        &line[PREFIX.len()..]
    } else {
        return None;
    };
    json_line(trim_ascii(payload))
}

/// Trims ASCII whitespace from both ends of `bytes`.
fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

/// The JSON in one line, if the line carries one.
///
/// A trailing carriage return is trimmed: CRLF endings are legal in SSE and
/// in NDJSON, and `serde_json` rejects a payload with one left on it.
fn json_line(line: &[u8]) -> Option<serde_json::Value> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    serde_json::from_slice(line).ok()
}

/// Records a streamed reply's usage when the upstream ends.
///
/// Wave D buffered only the non-streaming arm, on the argument that counting a
/// stream costs SSE parsing on the hot path — which left the ledger blank for
/// exactly the traffic agentic clients send most, and left the pre-dispatch
/// budget gate under-enforcing it. This closes that split without putting any
/// parsing of whole frames on the frame path: the tee reads the stream's lines
/// as they arrive through a [`UsageScanner`], relays every byte untouched, and
/// records what the dialect's usage shape carried when the upstream ends.
/// Every streamed reply is wrapped, ledger or not, because `/metrics` is
/// unconditional and a stream's usage is as much an observation as a ledger
/// row.
///
/// # What this deliberately does not do
///
/// * No record on a client disconnect: the tee drops with the response, and a
///   stream that never delivered its final frame is one whose usage was
///   never observed. Billing a guess is worse than billing nothing.
/// * No record when the dialect's usage frame is absent — an OpenAI stream
///   without `stream_options.include_usage` carries no counts in-band at all,
///   and the honest entry is none, not an estimate.
/// * Headers stay zeroed on streams: they are sent before the first byte, so
///   the count is not knowable yet; the ledger is where a stream's usage
///   lands.
/// * A line over [`USAGE_FRAME_CAP`] is dropped, not held: an upstream that
///   sends an endless line must not be able to grow the scanner's buffer.
///   The drop ends at that line's own newline, so the line after it is still
///   read. The relay is unaffected — what the client receives never depends
///   on what the scanner kept.
/// * A usage frame split across chunk boundaries is pieced together, because
///   HTTP chunked encoding splits wherever the upstream's writer's buffer
///   boundary falls, and `reqwest` yields at network-chunk boundaries rather
///   than SSE-event boundaries. The scanner assembles a line across chunks
///   and scans it once it is complete.
/// * One served request is one observation: the streaming arm writes its
///   trace line and audit row once, where the non-streaming arm writes
///   theirs. Writing them from both halves of the streaming arm wrote each
///   row three times, and the audit ledger counted one reply three times.
#[derive(Clone)]
struct StreamServing {
    provider: String,
    model: Strng,
    attempts: u16,
    observation: crate::telemetry::ChainObservation,
}

#[derive(Clone)]
enum UsageAttribution {
    /// Scan usage from the final outer stream.
    OuterStream,
    /// Candidate bytes are not accountable unless the heal proves clean.
    UncommittedCandidate,
    /// Usage scanned while judging a sibling that proved clean.
    Transferred(Option<serde_json::Value>),
}

#[derive(Clone)]
struct ServingState {
    serving: Option<StreamServing>,
    usage: UsageAttribution,
    generation: u64,
}

/// Serving identity shared by a continuation relay and its single outer usage tee.
#[derive(Clone)]
struct ServingAttribution(Arc<Mutex<ServingState>>);

impl ServingAttribution {
    fn new(
        provider: &ProviderId,
        model: &Strng,
        attempts: u16,
        observation: crate::telemetry::ChainObservation,
    ) -> Self {
        Self(Arc::new(Mutex::new(ServingState {
            serving: Some(StreamServing {
                provider: provider.as_str().to_owned(),
                model: model.clone(),
                attempts,
                observation,
            }),
            usage: UsageAttribution::OuterStream,
            generation: 0,
        })))
    }

    /// A deferred body has not selected a serving dispatch yet.
    fn pending() -> Self {
        Self(Arc::new(Mutex::new(ServingState {
            serving: None,
            usage: UsageAttribution::OuterStream,
            generation: 0,
        })))
    }

    /// Moves accounting to a replacement upstream and invalidates the old scanner frames.
    fn replace(
        &self,
        provider: &ProviderId,
        model: &Strng,
        attempts: u16,
        observation: crate::telemetry::ChainObservation,
    ) {
        self.replace_inner(
            provider,
            model,
            attempts,
            observation,
            UsageAttribution::OuterStream,
        );
    }

    /// Attributes usage scanned while judging a whole-answer replacement stream.
    fn replace_scanned(
        &self,
        provider: &ProviderId,
        model: &Strng,
        attempts: u16,
        observation: crate::telemetry::ChainObservation,
        usage: Option<serde_json::Value>,
    ) {
        self.replace_inner(
            provider,
            model,
            attempts,
            observation,
            UsageAttribution::Transferred(usage),
        );
    }

    fn replace_inner(
        &self,
        provider: &ProviderId,
        model: &Strng,
        attempts: u16,
        observation: crate::telemetry::ChainObservation,
        usage: UsageAttribution,
    ) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.serving = Some(StreamServing {
            provider: provider.as_str().to_owned(),
            model: model.clone(),
            attempts,
            observation,
        });
        state.usage = usage;
        state.generation = state.generation.wrapping_add(1);
    }

    /// Marks whole-answer candidate bytes as not yet accountable to any target.
    fn begin_candidate(&self) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.usage = UsageAttribution::UncommittedCandidate;
        state.generation = state.generation.wrapping_add(1);
    }

    fn snapshot(&self) -> ServingState {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[derive(Clone)]
struct ContinuationAccounting {
    state: AppState,
    trace_id: String,
    serving: ServingAttribution,
}

struct UsageTee {
    /// The upstream stream, wrapped in place inside [`Upstream::stream`].
    inner: Pin<Box<dyn Stream<Item = Bytes> + Send>>,
    /// Reads the dialect's usage out of the stream as it arrives.
    scanner: UsageScanner,
    /// State cloned once per request (all `Arc`s); read only at record time.
    state: AppState,
    /// Accounting name for whoever the gate verified, or the anonymous
    /// sentinel — the same spelling the non-streaming arm records under.
    key_id: String,
    /// Actual serving target, replaceable only by a continuation upstream.
    serving: ServingAttribution,
    generation: u64,
    /// The COMBO the client asked for, recorded beside the serving model.
    ///
    /// A different fact from `model`: the model is what the provider answered
    /// and the combo is what the client called. The pricing lookup needs the
    /// first; a per-combo figure needs the second, and two combos sharing a
    /// target would otherwise be indistinguishable.
    combo: String,
    /// The conversation the client named, or `None` when it named none — the
    /// key the cached-prefix row is written under.
    session: Option<String>,
    dispatched: Instant,
    /// `dispatched.elapsed()` at the first chunk the upstream sent — the
    /// stream's time-to-first-byte, which the ledger records as `ttft_ms`.
    /// `None` until a chunk arrives; a stream that ends empty never had one.
    first_byte: Option<std::time::Duration>,
}

impl Stream for UsageTee {
    type Item = Bytes;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        let this = self.get_mut();
        this.sync_serving();
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(chunk)) => {
                this.sync_serving();
                if this.first_byte.is_none() {
                    this.first_byte = Some(this.dispatched.elapsed());
                }
                this.scanner.feed(&chunk);
                Poll::Ready(Some(chunk))
            }
            Poll::Ready(None) => {
                this.sync_serving();
                // The stream may end without a final newline; the scanner reads
                // that trailing partial line as a complete one, so a usage
                // frame the upstream did send is not lost to its last byte.
                this.scanner.finish();
                this.record();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl UsageTee {
    /// Drops the previous upstream's usage frames when a continuation replaces it.
    fn sync_serving(&mut self) {
        let state = self.serving.snapshot();
        if state.generation != self.generation {
            self.scanner.reset();
            self.first_byte = None;
            self.generation = state.generation;
        }
    }

    /// The same observation [`read_and_record`] makes for a buffered reply.
    ///
    /// Split out so the streaming arm reaches `metrics.work` too: `record` runs
    /// on the last poll, which is the only moment a stream's usage is knowable,
    /// and the headers carrying the counts are already gone by then.
    fn observe(&self, usage: &serde_json::Value, serving: &StreamServing) {
        let meta = ResponseMeta::from_upstream(
            &self.state.config.prices,
            &serving.provider,
            &serving.model,
            usage,
        );
        self.state.metrics.work.observe(&ar_obs::Request {
            provider: &serving.provider,
            family: price_family(&meta),
            decision: serving
                .observation
                .decision
                .unwrap_or(ar_obs::Decision::Primary),
            cache: ar_obs::Cache::Miss,
            queue: ar_obs::Queue::Direct,
            queue_pos: 0,
            attempts: serving.attempts,
            tokens_in: u64::from(meta.tokens_in()),
            tokens_out: u64::from(meta.tokens_out()),
            cost_micros: meta.cost().usd.micros,
            duration_us: u64::try_from(self.dispatched.elapsed().as_micros()).unwrap_or(u64::MAX),
            queue_wait_us: 0,
        });
    }

    /// The streamed arm's half of [`record_obs`], with the same split: full
    /// figure in the trace line, bounded tuple in the audit row. Takes the
    /// already-parsed usage rather than re-reading the retained frames.
    fn record_obs(&self, usage: &serde_json::Value, serving: &StreamServing) {
        if self.state.obs.is_none() {
            return;
        }
        // Latency is the request's full wait, as the work metric reports it. The
        // trace and audit rows read 0 for every stream without it.
        let meta = ResponseMeta::from_upstream(
            &self.state.config.prices,
            &serving.provider,
            &serving.model,
            usage,
        )
        .with_latency(self.dispatched.elapsed());
        record_obs(
            &self.state,
            Some(&self.key_id),
            &serving.provider,
            &serving.model,
            &meta,
            serving.attempts,
        );
    }

    /// Reads what the scanner saw and records it — the only place this tee
    /// reads frame content, on the last poll, after every byte has been
    /// relayed.
    fn record(&self) {
        let state = self.serving.snapshot();
        let Some(serving) = state.serving else {
            return;
        };
        let usage = match state.usage {
            UsageAttribution::OuterStream => self.scanner.usage(),
            UsageAttribution::UncommittedCandidate => None,
            UsageAttribution::Transferred(usage) => usage,
        };
        let Some(usage) = usage else {
            return;
        };
        self.observe(&usage, &serving);
        // The trace line and the audit row are written once, here: `observe`
        // writes the metric, and this is the one place the write path runs.
        // Writing them from both halves wrote each row three times for one
        // streamed request, and the audit ledger then counted the same reply
        // three times over.
        self.record_obs(&usage, &serving);
        // The cached-prefix row, from the same usage the ledger just read: a
        // reply reports the count once, so this is the only moment the signal
        // exists. `None` when the client named no session, which keeps the
        // table empty instead of filing every anonymous caller under one row.
        if let Some(session) = self.session.as_deref() {
            let cached = cached_prefix_of(&usage);
            if cached > 0 {
                self.state.prefixes.record(
                    session,
                    &ProviderId::new(&serving.provider),
                    &serving.model,
                    cached,
                );
            }
        }
        let Some(ledger) = self.state.ledger.as_ref() else {
            return;
        };
        let who = ar_tokens::Who {
            key_id: &self.key_id,
            provider: &serving.provider,
            model: &serving.model,
            combo: &self.combo,
        };
        let duration_ms = u64::try_from(self.dispatched.elapsed().as_millis()).unwrap_or(u64::MAX);
        let ttft_ms = self
            .first_byte
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        if let Err(error) = record_usage(
            ledger,
            &who,
            &usage,
            &self.state.config.prices,
            duration_ms,
            ttft_ms,
            serving.observation.serving.as_ref(),
        ) {
            // Same contract as the non-streaming arm: never fail the client.
            tracing::warn!(%error, "usage ledger write failed for a streamed reply");
        }
    }
}

/// Records usage with serving-dispatch correlation when telemetry persistence
/// succeeded, and retains the legacy uncorrelated row otherwise.
fn record_usage(
    ledger: &std::sync::Mutex<ar_tokens::Ledger>,
    who: &ar_tokens::Who<'_>,
    usage: &serde_json::Value,
    pricing: &ar_tokens::PricingTable,
    duration_ms: u64,
    ttft_ms: u64,
    serving: Option<&crate::telemetry::ServingDispatch>,
) -> Result<(), String> {
    let ledger = ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(serving) = serving {
        ledger
            .record_response_correlated(
                who,
                usage,
                epoch_now(),
                pricing,
                ar_tokens::UsageTiming {
                    duration_ms,
                    ttft_ms,
                },
                &serving.correlation(),
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
    } else {
        ledger
            .record_response(who, usage, epoch_now(), pricing, duration_ms, ttft_ms)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// Wraps a succeeded stream so its usage is recorded, or leaves it alone.
///
/// Only the arm that can carry usage is touched: a non-stream outcome is
/// buffered and recorded by [`read_and_record`] before this runs, and a failed
/// dispatch has no usage to count. The model the ledger rows for this stream
/// carry is the target's own, read off the outcome before it moves: a provider
/// serving several models needs its rows separated, and the combo name the
/// client spelled cannot separate them.
#[expect(
    clippy::too_many_arguments,
    reason = "stream accounting inputs and terminal chain observation are distinct"
)]
fn account_stream(
    outcome: &mut AttemptOutcome,
    state: &AppState,
    dialect: Dialect,
    key_id: Option<&str>,
    combo: &str,
    session: Option<&str>,
    dispatched: Instant,
    observation: &crate::telemetry::ChainObservation,
) -> Option<ServingAttribution> {
    // Before the destructure below, which holds the outcome's borrow.
    let attempts = outcome.attempts();
    let AttemptOutcome::Succeeded {
        provider,
        model,
        upstream,
        ..
    } = outcome
    else {
        return None;
    };
    let serving = ServingAttribution::new(provider, model, attempts, observation.clone());
    // No guard: /metrics is unconditional, so a streamed reply always needs
    // observing, and gating the tee on the (optional) ledger meant a no-ledger
    // config recorded no streamed usage at all. The ledger write inside
    // `record` stays conditional, which is where "no ledger" actually means
    // something.
    let inner = std::mem::replace(&mut upstream.stream, Box::pin(futures::stream::empty()));
    upstream.stream = Box::pin(UsageTee {
        inner,
        scanner: UsageScanner::new(dialect),
        state: state.clone(),
        key_id: key_id.unwrap_or("anonymous").to_owned(),
        session: session.map(str::to_owned),
        serving: serving.clone(),
        generation: 0,
        // `Arc<str>` copy is a refcount bump; `to_owned` on the borrowed tail
        // of the destructure would allocate a second one for nothing.
        combo: combo.to_owned(),
        dispatched,
        first_byte: None,
    });
    Some(serving)
}

/// Runs one `pipeline` request: each target is a stage, in order.
///
/// The engine is [`ar_route::dispatch_pipeline`]: the chain is strictly
/// sequential, stage N+1's request carries stage N's answer as its only
/// turn, and only the final stage's response is the answer. A failed stage
/// ends the chain — a fallback here would be a different strategy wearing a
/// pipeline's name, because the next provider answers a *different* question
/// when it receives the previous stage's output.
async fn pipeline_response(
    state: &AppState,
    canonical: &CanonicalRequest,
    plan: &RoutePlan,
    dialect: Dialect,
    dispatched: Instant,
    policy_key: &str,
) -> Response {
    let combo = state.config.combo(canonical.model.as_ref());
    let stage_candidates = state.config.candidates(combo);
    if stage_candidates.is_empty() {
        return error_because(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_provider",
            "nothing_configured",
            "the pipeline has no dispatchable stage; `ar doctor` lists what is missing",
        );
    }
    // The per-target budget reaches the pipeline too: a stage whose own
    // budget is spent would fail the whole chain, and the stages are not a
    // fallback chain — each one answers a different question.
    let stage_candidates = match budget_filtered_candidates(
        state,
        policy_key,
        canonical.model.as_ref(),
        &stage_candidates,
    ) {
        Ok(candidates) => candidates,
        Err(refusal) => return *refusal,
    };
    let outcome = match deadline_timeout(
        canonical.deadline,
        state.config.stream_deadline(canonical.model.as_ref()),
        ar_route::dispatch_pipeline(&stage_candidates, canonical, state.exec.as_ref()),
    )
    .await
    {
        Err(_elapsed) => {
            let deadline = state.config.stream_deadline(canonical.model.as_ref());
            return error_because(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "model_deadline",
                &format!(
                    "model {:?} produced no pipeline answer within {}s",
                    canonical.model.as_ref(),
                    deadline.as_secs()
                ),
            );
        }
        Ok(outcome) => outcome,
    };
    state
        .metrics
        .observe_attempts(u64::try_from(outcome.trace.len()).unwrap_or(u64::MAX));

    // A chain that ended early has no answer to relay: the stage that failed
    // is named, because a client that sent a pipeline wants to know *where* it
    // stopped, not that the gateway is unwell.
    let Some(upstream) = outcome.upstream else {
        let failed = outcome.failed_at.unwrap_or(0);
        let reason = outcome
            .trace
            .get(failed)
            .and_then(|v| v.error.clone())
            .unwrap_or_else(|| "the pipeline stopped before its last stage".to_owned());
        return error_because(
            outcome.status(),
            "pipeline_failed",
            "stage_failed",
            &format!(
                "stage {} of {} failed: {reason}",
                failed + 1,
                outcome.trace.len()
            ),
        );
    };

    let outcome = AttemptOutcome::Succeeded {
        // The **last** stage served the answer — the earlier stages are
        // inputs to it, not the answer. Naming the first stage would put a
        // provider in the `x-ar-decision` header that did not serve the
        // client, which is the one field an operator reads to find out who
        // answered.
        provider: outcome
            .trace
            .last()
            .map_or_else(|| ProviderId::new("-"), |v| v.provider.clone()),
        model: plan
            .chain
            .last()
            .map_or_else(|| ar_route::Strng::from("-"), |t| t.model.clone()),
        attempts: u16::try_from(outcome.trace.len()).unwrap_or(u16::MAX),
        diagnostic: None,
        upstream,
    };
    let meta = ResponseMeta::default().with_latency(dispatched.elapsed());
    decorate(
        outcome,
        state.resilience.clone(),
        canonical.stream,
        dialect,
        plan.strategy,
        Stages {
            failures: FailureSink::none(),
            continuation: None,
            compression: "default;engines=-".to_owned(),
            cache_state: ar_cache::CacheState::Bypass,
            cache_key: None,
            planned_target: None,
            cache: None,
            model: ar_route::Strng::from(canonical.model.as_ref()),
            cache_control: CacheControl::default(),
            meta,
            session_rejected: false,
        },
        &plan.chain,
    )
}

/// Runs one `fusion` request: fan the panel out, then optionally synthesize.
///
/// The panel fan-out is [`ar_route::dispatch_fusion`], unchanged — it returns the
/// first member's 2xx and the full trace. With no judge configured (the
/// reference's default) that IS the answer and it is relayed as one. With a
/// judge, the panel's texts are composed into a second dispatch whose answer
/// replaces it; any failure of that second call — refused, non-2xx, unreadable —
/// degrades to the panel answer, because throwing away a completed fan-out over
/// one synthesis call is the worse outcome for the client.
async fn fusion_response(
    state: &AppState,
    canonical: &CanonicalRequest,
    plan: &RoutePlan,
    dialect: Dialect,
    dispatched: Instant,
    savings_tokens: u32,
    policy_key: &str,
) -> Response {
    let combo = state.config.combo(canonical.model.as_ref());
    let panel_candidates = state.config.candidates(combo);
    if panel_candidates.is_empty() {
        return error_because(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_provider",
            "nothing_configured",
            "the fusion panel has no dispatchable target; `ar doctor` lists what is missing",
        );
    }
    // The per-target budget reaches the panel too: a member whose own budget
    // is spent would spend the operator's money for an answer nobody can use.
    let panel_candidates = match budget_filtered_candidates(
        state,
        policy_key,
        canonical.model.as_ref(),
        &panel_candidates,
    ) {
        Ok(candidates) => candidates,
        Err(refusal) => return *refusal,
    };
    let mut outcome = match deadline_timeout(
        canonical.deadline,
        state.config.stream_deadline(canonical.model.as_ref()),
        ar_route::dispatch_fusion(
            canonical.session.as_deref(),
            canonical.model.as_ref(),
            &panel_candidates,
            canonical,
            state.exec.as_ref(),
        ),
    )
    .await
    {
        Err(_elapsed) => {
            let deadline = state.config.stream_deadline(canonical.model.as_ref());
            return error_because(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "model_deadline",
                &format!(
                    "model {:?} produced no panel answer within {}s",
                    canonical.model.as_ref(),
                    deadline.as_secs()
                ),
            );
        }
        Ok(outcome) => outcome,
    };

    let panel_attempts = outcome.trace.len();
    state.metrics.observe_attempts(panel_attempts as u64);

    // Build the panel texts before the winner's stream is consumed: the
    // synthesis needs every member's answer, and a streamed panel member would
    // have to be read twice otherwise.
    // The panel texts move into the judge call rather than being borrowed: an
    // outcome's own `Upstream` is a boxed stream that is `Send` but not `Sync`,
    // so holding `&outcome` across this await would make the handler's future
    // non-`Send`. The texts are all this needs, and they are plain data.
    let panel_answers = std::mem::take(&mut outcome.answers);
    let synthesized = match plan.judge.as_ref() {
        Some(judge) => Some(fusion_synthesis(state, canonical, panel_answers, judge).await),
        None => None,
    };

    let (upstream, provider, attempts) = match synthesized {
        // The judge answered: its own body is the response, relayed exactly as
        // it arrived, and the panel's members plus the judge's dispatch is the
        // request's real cost.
        //
        // A judged outcome always carries the judge's response — `synthesize`
        // clears `judged` on the two paths that produce none (a refused panel,
        // and a 2xx whose body extracted to nothing) — but the type cannot say
        // so, so an unreachable state degrades to the panel's winner rather than
        // panicking a request.
        Some(JudgeOutcome {
            judged: true,
            upstream: Some(upstream),
            ..
        }) => (
            upstream,
            plan.judge.clone(),
            panel_attempts.saturating_add(1) as u16,
        ),
        // No judge, or a judge that failed: the panel's first 2xx is the answer.
        // The provider is read before the upstream is moved out of the outcome.
        _ => {
            let provider = outcome.winner().cloned();
            match outcome.upstream {
                Some(upstream) => (upstream, provider, panel_attempts as u16),
                None => {
                    return fusion_empty_panel(&outcome);
                }
            }
        }
    };

    let outcome = AttemptOutcome::Succeeded {
        provider: provider.unwrap_or_else(|| ProviderId::new("unknown")),
        // The fusion panel's judge or winner is the serving target. Its provider
        // is resolved above, but the model stays whatever the request carried:
        // `synthesize` dispatches the judge with the request's own canonical
        // body, and a panel member's answer is not a model this outcome can
        // name. Stamping the combo keeps the header honest.
        model: Strng::from(canonical.model.as_ref()),
        attempts,
        diagnostic: None,
        upstream,
    };
    let meta = ResponseMeta::default()
        .with_latency(dispatched.elapsed())
        .with_savings_tokens(savings_tokens);
    decorate(
        outcome,
        state.resilience.clone(),
        canonical.stream,
        dialect,
        plan.strategy,
        Stages {
            // Fusion has no client key in scope, so its cut streams are not logged.
            failures: FailureSink::none(),
            continuation: None,
            compression: String::new(),
            cache_state: CacheState::Bypass,
            cache_key: None,
            planned_target: None,
            cache: None,
            model: canonical.model.clone(),
            cache_control: CacheControl::default(),
            meta,
            session_rejected: false,
        },
        &plan.chain,
    )
}

/// The judge dispatch for one fusion panel, with its failure captured rather
/// than propagated.
///
/// The panel texts come from the fan-out's own buffer ([`FusionOutcome::answers`]),
/// so synthesis costs one upstream call and no extra reads. The judge's request
/// is non-streaming: a fusion answer is a complete answer, and relaying the
/// judge's token stream would hand the client a stream in place of the fusion
/// it asked for.
async fn fusion_synthesis(
    state: &AppState,
    canonical: &CanonicalRequest,
    answers: Vec<(ProviderId, String)>,
    judge: &ProviderId,
) -> JudgeOutcome {
    let panel = JudgePanel::new(answers);
    let task = request_text(canonical);
    synthesize(
        &panel,
        &JudgeTarget::provider(judge.as_str()),
        &task,
        state.exec.as_ref(),
    )
    .await
}

/// The user's request as the judge should see it: the original messages, or a
/// `task` label when the inbound body carried no readable text.
fn request_text(canonical: &CanonicalRequest) -> String {
    canonical
        .body
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| *b as char)
        .take(4096)
        .collect::<String>()
        .replace("\n", " ")
        .replace("\r", " ")
        .replace('"', " ")
}

/// The 502/503 a fusion panel produces when no member answered.
fn fusion_empty_panel(outcome: &ar_route::FusionOutcome) -> Response {
    let status = outcome.status();
    error_because(
        status,
        if status == StatusCode::SERVICE_UNAVAILABLE {
            "no_panel"
        } else {
            "panel_unavailable"
        },
        "fusion_panel",
        &format!(
            "no fusion panel member answered: {}",
            outcome
                .trace
                .iter()
                .map(|v| format!("{}={:?}", v.provider.as_str(), v.status))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )
}

/// What the cache and compression stages decided, for the response to carry.
///
/// One struct because these four are one decision, made in one order and read in
/// one place: the compression plan resolved, then the cache consulted, then
/// whatever the cache said about this request. Threading them as four parameters
/// is what let [`decorate`] reach eight arguments.
/// A fallback target available to take over a cut stream.
#[derive(Clone)]
pub(crate) struct ContinuationTarget {
    pub(crate) provider: ProviderId,
    pub(crate) model: Strng,
    pub(crate) continue_on_cut: bool,
}

/// What a cut stream needs to resume on another target: the executor, the
/// canonical body the client sent, and the remaining chain targets that speak OpenAI.
/// For a zero-token cut, any sibling target can take over transparently.
/// For a mid-stream cut, targets marked `continue_on_cut` can resume with prefill.
#[derive(Clone)]
pub(crate) struct Continuation {
    pub(crate) exec: Arc<dyn ArExec>,
    pub(crate) body: Bytes,
    pub(crate) targets: Vec<ContinuationTarget>,
    /// ROUTE-18 / D26: what a whole-answer heal needs to run a real sweep —
    /// the remaining chain as the attempt loop sees it, plus the resilience
    /// state, pins, caps and deadline budget the deferred re-ask already
    /// carries. Without these the heal sites could only `post_chat` each
    /// target bare: no credential rotation, no cooldowns, no breaker
    /// accounting, no first-frame gate.
    pub(crate) chain: Vec<ChainTarget>,
    pub(crate) resilience: Arc<Resilience>,
    pub(crate) lkgp: Arc<ar_route::LkgpPins>,
    pub(crate) max_attempts: usize,
    pub(crate) resilience_cfg: ar_route::AttemptResilience,
    pub(crate) deadline_budget: Duration,
    pub(crate) requested_model: Strng,
    /// The request declares tools or carries tool traffic, so a mid-stream
    /// prefill continuation would splice a *different* model's partial
    /// `tool_calls` JSON onto this stream — corrupt arguments the client
    /// cannot repair. Whole-answer heals re-dispatch the original body and
    /// stay enabled; only the prefill resume is gated.
    pub(crate) tool_calling: bool,
    accounting: Option<ContinuationAccounting>,
}

/// The assistant text a streamed OpenAI chat reply had already sent, read from its
/// SSE frames as they pass the relay.
///
/// A reply that called a tool is not resumable: a half-sent call's arguments cannot
/// be continued as prose. A reply that already finished is not resumable either,
/// because nothing is missing.
///
/// AR-8 adds a fourth case, and it is the one that was reaching clients: a
/// stream that closed *cleanly* having delivered no answer at all. HTTP 200,
/// 5687 characters of `reasoning_content`, zero of `content`,
/// `finish_reason: length`, spliced into a tidy end-of-stream — measured
/// 2026-11-29 on the live `quick-stack` lane against
/// `nvidia/stepfun-ai/step-5-preview`. It reaches the client because it was
/// never cut, so neither the first-byte gate nor the cut-healing path could
/// see it, and `finished` was already true so nothing looked resumable.
///
/// [`Self::content`] is therefore tracked apart from [`Self::text`]: reasoning
/// is not an answer, so a stream whose only text is reasoning has nothing to
/// continue and must be re-asked outright. [`Self::text`] keeps holding
/// reasoning because a cut reply that was still thinking *and* had said
/// something has a real prefill to continue.
#[derive(Default)]
struct SentText {
    /// A frame split across chunks, kept until its newline arrives.
    pending: Vec<u8>,
    text: String,
    /// The visible answer only: `delta.content`, never `reasoning_content`.
    content: String,
    tools: bool,
    finished: bool,
}

impl SentText {
    fn feed(&mut self, chunk: &[u8]) {
        self.pending.extend_from_slice(chunk);
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                self.finished = true;
                continue;
            }
            let Ok(frame) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            if let Some(choice) = frame.pointer("/choices/0") {
                if let Some(piece) = choice
                    .pointer("/delta/content")
                    .or_else(|| choice.pointer("/delta/reasoning_content"))
                    .or_else(|| choice.pointer("/delta/reasoning"))
                    .and_then(serde_json::Value::as_str)
                {
                    self.text.push_str(piece);
                }
                if let Some(piece) = choice
                    .pointer("/delta/content")
                    .and_then(serde_json::Value::as_str)
                {
                    self.content.push_str(piece);
                }
                if choice.pointer("/delta/tool_calls").is_some() {
                    self.tools = true;
                }
            }
            if let Some(piece) = frame
                .pointer("/delta/text")
                .and_then(serde_json::Value::as_str)
            {
                self.text.push_str(piece);
                self.content.push_str(piece);
            }
            if closes_stream(&frame) {
                self.finished = true;
            }
        }
    }

    /// The prefill to resume with, or `None` when the reply cannot honestly be continued.
    fn resumable(&self) -> Option<&str> {
        (!self.tools && !self.finished && !self.text.is_empty()).then_some(self.text.as_str())
    }

    /// Whether the stream ended having said nothing a client can read.
    ///
    /// Distinct from [`Self::resumable`], which answers *what* to continue with.
    /// This answers *whether there is anything to continue at all*: a stream
    /// that reached its finish reason on reasoning alone, or whose visible text
    /// is a degenerate glue-run, closed cleanly and delivered no answer, and the
    /// cut paths above cannot reach it.
    fn delivered_no_answer(&self) -> bool {
        !self.tools && (self.content.trim().is_empty() || is_glued_answer(&self.content))
    }
}

/// Whether a visible answer is a detokenizer glue-run rather than words.
///
/// A lost leading-space signal leaves the tokens right and the boundaries gone,
/// so three scripts arrive mashed into one word (`beginghiageогиse202`,
/// `mis-hand-mediaHero701`). Prose carries a space, a tab, a newline or a CJK
/// full-width space in its first 160 characters; a glue-run carries none
/// anywhere. A stream of *only* CJK is exempt, because Chinese and Japanese
/// never had spaces to lose.
fn is_glued_answer(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 80 {
        return false;
    }
    let head: String = trimmed.chars().take(160).collect();
    if head
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{3000}'))
    {
        return false;
    }
    let scripts = trimmed
        .chars()
        .filter(|c| c.is_alphabetic())
        .map(script_family)
        .collect::<std::collections::BTreeSet<_>>();
    scripts.len() > 1
}

/// Whether a relayed frame carries anything a client can read.
///
/// Used only to decide whether a frame may be withheld: a frame with text in it
/// is never withheld, because the text matters more than where the stream ends.
fn frame_carries_text(frame: &serde_json::Value) -> bool {
    let text = |path: &str| {
        frame
            .pointer(path)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|piece| !piece.is_empty())
    };
    text("/choices/0/delta/content")
        || text("/delta/text")
        || frame.pointer("/choices/0/delta/tool_calls").is_some()
}

/// Whether a relayed chunk is *only* upstream error frames — the streamed form
/// of a refusal (`{"error":{…}}` as an SSE `data:` event, or a bare JSON body
/// with no SSE framing at all).
///
/// ROUTE-17 / D25. Error frames are upstream noise the router must judge before
/// the client sees them: relayed verbatim they read as "interrupted streaming"
/// — the 2026-12-07 incident, where a `200` + `{"error":…}` body reached the
/// client because nothing between the exec boundary and the socket looked at
/// the bytes. A chunk carrying any non-error frame — content, metadata, a
/// half-written line — is not error-only, so withholding errs toward relaying:
/// a parser's opinion is not proof of failure.
fn chunk_is_error_only(chunk: &[u8]) -> bool {
    let text = String::from_utf8_lossy(chunk);
    let mut saw_error = false;
    for line in text.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };
        if frame.get("error").is_some() && !frame_carries_text(&frame) {
            saw_error = true;
        } else {
            return false;
        }
    }
    if saw_error {
        return true;
    }
    // A bare JSON body — some upstreams answer `stream: true` with a plain
    // error envelope and no SSE framing.
    if !text.contains("data:")
        && let Ok(frame) = serde_json::from_str::<serde_json::Value>(text.trim())
    {
        return frame.get("error").is_some() && !frame_carries_text(&frame);
    }
    false
}

/// Whether a relayed chunk carries nothing but stream-end sentinels —
/// `data: [DONE]` lines and the blank/`event:` framing around them.
///
/// The deferred re-ask counts *delivered* chunks to decide a stream said
/// nothing; a sentinel is not an answer, so it must not count.
fn chunk_is_done_only(chunk: &[u8]) -> bool {
    let text = String::from_utf8_lossy(chunk);
    let mut saw_done = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        match line.strip_prefix("data:") {
            Some(data) if data.trim() == "[DONE]" => saw_done = true,
            _ => return false,
        }
    }
    saw_done
}

/// Whether a relayed frame is one the stream ends on. The one reading of
/// "this stream is over" that both [`SentText`] and [`StreamTail`] agree on.
fn closes_stream(frame: &serde_json::Value) -> bool {
    let said = |value: Option<&serde_json::Value>| value.is_some_and(|v| !v.is_null());
    said(frame.pointer("/choices/0/finish_reason"))
        // A provider that reports the stop outside a decision carries it at the
        // top level of a frame with no choice at all. The live upstream writes
        // `{"choices":[],"finish_reason":"length"}` on a spent budget, so a
        // reader that only looked under `choices` would call that stream whole.
        || (said(frame.get("finish_reason")) && frame.pointer("/choices/0").is_none())
        || said(frame.pointer("/delta/stop_reason"))
        || frame.get("type").and_then(serde_json::Value::as_str) == Some("message_stop")
}

/// The withheld end of a relayed reply: every line a reader treats as the end of
/// the stream, kept back until that stream's answer has been judged.
///
/// A client stops reading at the frame that ends the reply — `data: [DONE]` for
/// every OpenAI SDK, and the `finish_reason` frame for the ones that do not lean
/// on the sentinel. Relaying a failed stream's end *before* a sibling's frames
/// therefore puts the healed answer past the point where the client stopped
/// looking, which is the same as not healing at all. Measured live 2026-11-29:
/// the repaired body carried the sibling's 3183 characters of reasoning, and its
/// own `[DONE]`, after a `[DONE]` no reader would pass — so a reasoning-only
/// stream still read as an empty reply, only longer.
///
/// So the end is withheld and released only when the stream it belongs to
/// stands. A reply that is not healed flushes it through, and is byte-identical
/// to relaying the upstream's bytes straight to the client — the invariant this
/// type exists to keep.
#[derive(Default)]
struct StreamTail {
    /// A line split across chunks, kept until its newline arrives.
    pending: Vec<u8>,
    /// Complete lines withheld from the client. They arrived before `pending`,
    /// so they are released before it.
    held: Vec<u8>,
    /// Whether the line just read was withheld, so that the blank line which
    /// ends its event is withheld with it.
    holding: bool,
}

impl StreamTail {
    /// Reads a chunk and returns the bytes to relay now: every complete line
    /// except the ones that end the stream.
    fn feed(&mut self, chunk: &[u8]) -> Option<Bytes> {
        let mut now = Vec::new();
        self.pending.extend_from_slice(chunk);
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line);
            if holds_stream_end(&text) {
                self.held.extend_from_slice(&line);
                self.holding = true;
            } else if self.holding && text.trim().is_empty() {
                // The blank line that terminates the withheld event.
                self.held.extend_from_slice(&line);
            } else {
                self.holding = false;
                now.extend_from_slice(&line);
            }
        }
        (!now.is_empty()).then(|| Bytes::from(now))
    }

    /// Everything still withheld, in the order it arrived. `None` when nothing
    /// is held, which is the common case: a stream that was never judged has
    /// already had all of its bytes relayed.
    fn release(&mut self) -> Option<Bytes> {
        self.holding = false;
        if self.held.is_empty() && self.pending.is_empty() {
            return None;
        }
        let mut all = std::mem::take(&mut self.held);
        all.extend_from_slice(&self.pending);
        self.pending.clear();
        Some(Bytes::from(all))
    }
}

/// Whether a relayed line is one a reader treats as the end of the reply.
///
/// Only a line that carries no visible text is withheld. A provider that puts
/// its last token and its finish marker in one frame must keep the token, so
/// that frame is relayed and a heal behind it is lost — the lesser evil against
/// withholding a client's only text. OpenAI's own shape is an empty delta with
/// the marker, which is what every live reply here carries.
fn holds_stream_end(line: &str) -> bool {
    let Some(data) = line.trim().strip_prefix("data:") else {
        return false;
    };
    let data = data.trim();
    if data == "[DONE]" {
        return true;
    }
    let Ok(frame) = serde_json::from_str::<serde_json::Value>(data) else {
        return false;
    };
    !frame_carries_text(&frame) && closes_stream(&frame)
}

/// A coarse script family, for the one comparison the glue rule needs. Not a
/// Unicode script table: Latin, Han, Kana, Cyrillic, Greek and the
/// Arabic/Hebrew block are the families that actually collide in a scramble.
fn script_family(ch: char) -> u8 {
    match ch {
        '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' => 2,
        '\u{3040}'..='\u{30ff}' => 3,
        '\u{0400}'..='\u{052f}' => 4,
        '\u{0370}'..='\u{03ff}' => 5,
        '\u{0590}'..='\u{08ff}' => 6,
        _ => 1,
    }
}

/// Whether the canonical body declares tools or already carries tool traffic.
///
/// Prefiltered on the bytes `tool`/`function` so plain chat bodies — the
/// common case — never pay the JSON walk; a prompt that merely *mentions*
/// tools parses and answers `false`, keeping continuation available for it. A body
/// that fails to parse also answers `false`, which is the pre-G5 behaviour —
/// the wrong answer only if the request really was tool-calling, and the
/// body was already validated upstream before it got this far.
fn request_uses_tools(body: &[u8]) -> bool {
    // Two needles: `tool` covers tools/tool_calls/role:tool, `function`
    // covers the legacy functions/function_call spellings — neither substring
    // contains the other.
    let mentions = body
        .windows(4)
        .any(|w| w == b"tool")
        || body.windows(8).any(|w| w == b"function");
    if !mentions {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    if value
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
        || value
            .get("functions")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|fns| !fns.is_empty())
    {
        return true;
    }
    value
        .get("messages")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                message.get("role").and_then(serde_json::Value::as_str) == Some("tool")
                    || message
                        .get("tool_calls")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|calls| !calls.is_empty())
                    || message
                        .get("function_call")
                        .is_some_and(|call| !call.is_null())
            })
        })
}

/// The canonical body for a resumed request: the client's own messages, then the
/// text already sent as a trailing assistant message marked `prefix`, aimed at
/// `model`. `None` when the body has no `messages` array to extend.
fn resume_body(body: &[u8], prefill: &str, model: &str) -> Option<Bytes> {
    let mut request: serde_json::Value = serde_json::from_slice(body).ok()?;
    request
        .get_mut("messages")?
        .as_array_mut()?
        .push(serde_json::json!({ "role": "assistant", "content": prefill, "prefix": true }));
    request["model"] = serde_json::json!(model);
    request["stream"] = serde_json::json!(true);
    serde_json::to_vec(&request).ok().map(Bytes::from)
}

/// A whole-answer heal stream: re-asks the original body through a bounded
/// attempt sweep over the remaining chain, then relays the winner's frames
/// under the same judging the main relay uses.
///
/// ROUTE-18 / D26. The heal sites this replaces called `exec.post_chat` per
/// target directly — no credential rotation beyond whatever `pick_key`
/// happened to skip, no breaker accounting, no first-frame gate, and a sibling
/// that opened with an error body had its frames relayed before anyone judged
/// them. `attempt_loop_full` is the machinery the deferred re-ask already
/// uses, so a heal now fails over, cools and rotates exactly like a first
/// dispatch.
///
/// The returned flag mirrors [`resumed`]'s `ends_cut`: `true` means no sibling
/// produced a clean answer and the caller should mark the stream cut. A
/// sibling that relayed partial bytes before cutting cannot be spliced onto,
/// so it ends the heal rather than starting another sweep.
fn heal_reask(plan: &Continuation) -> (ChunkStream, CutFlag) {
    let ends_cut: CutFlag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out = Arc::clone(&ends_cut);
    let chain = plan.chain.clone();
    let body = plan.body.clone();
    let model = plan.requested_model.clone();
    let exec = Arc::clone(&plan.exec);
    let resilience = Arc::clone(&plan.resilience);
    let lkgp = Arc::clone(&plan.lkgp);
    let max_attempts = plan.max_attempts;
    let resilience_cfg = plan.resilience_cfg;
    let budget = plan.deadline_budget;
    let accounting = plan.accounting.clone();
    let relayed: ChunkStream = Box::pin(async_stream::stream! {
        // A sibling that answers with nothing has just charged its provider's
        // breaker and cooled its keys inside the sweep, so the next sweep
        // reaches a different member. Bounded by the chain length: each round
        // must spend at least one target's failure for the next to differ.
        let mut rounds = 0usize;
        let bound = chain.len().max(1);
        loop {
            rounds += 1;
            let mut canonical =
                CanonicalRequest::new(&model, body.clone()).with_stream(true);
            canonical.deadline = Some(ar_route::Deadline::from_now(budget));
            let telemetry = accounting.as_ref().map(|accounting| {
                crate::telemetry::start(&accounting.trace_id, &canonical)
            });
            let observer = telemetry.clone().zip(accounting.as_ref()).map(
                |(telemetry, accounting)| {
                    crate::telemetry::ObserveOnDrop::new(&accounting.state, telemetry)
                },
            );
            let outcome = deadline_timeout(
                canonical.deadline,
                budget,
                ar_route::attempt_loop_observed(
                    &canonical,
                    &chain,
                    exec.as_ref(),
                    resilience.as_ref(),
                    Some(lkgp.as_ref()),
                    max_attempts,
                    Some(resilience_cfg),
                    telemetry,
                ),
            )
            .await;
            let observation = observer
                .as_ref()
                .map(|observer| observer.observe())
                .unwrap_or_default();
            let Ok(Ok(AttemptOutcome::Succeeded {
                provider,
                model: served_model,
                attempts,
                upstream,
                ..
            })) = outcome
            else {
                out.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            };
            if let Some(accounting) = &accounting {
                accounting.serving.begin_candidate();
            }
            let mut sibling = upstream.stream;
            let mut tail = StreamTail::default();
            let mut sent = SentText::default();
            let mut held_error: Vec<u8> = Vec::new();
            let mut usage_scanner = UsageScanner::new(Dialect::OpenAi);
            while let Some(chunk) = sibling.next().await {
                sent.feed(&chunk);
                if sent.text.is_empty() && chunk_is_error_only(&chunk) {
                    held_error.extend_from_slice(&chunk);
                    continue;
                }
                held_error.clear();
                if let Some(piece) = tail.feed(&chunk) {
                    usage_scanner.feed(&piece);
                    yield piece;
                }
            }
            let sibling_cut = upstream.cut.load(std::sync::atomic::Ordering::SeqCst)
                || !sent.finished
                || sent.delivered_no_answer();
            if !sibling_cut {
                // A sibling answered, so its own end is the one that closes
                // the reply.
                let end = tail.release();
                if let Some(piece) = &end {
                    usage_scanner.feed(piece);
                }
                usage_scanner.finish();
                if let Some(accounting) = &accounting {
                    accounting.serving.replace_scanned(
                        &provider,
                        &served_model,
                        attempts,
                        observation,
                        usage_scanner.usage(),
                    );
                }
                if let Some(piece) = end {
                    yield piece;
                }
                return;
            }
            if !sent.text.is_empty() || rounds >= bound {
                // Partial bytes already crossed — splicing another answer
                // behind them would corrupt the reply — or the chain is spent.
                out.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
            // The sibling said nothing at all: nothing was yielded but withheld
            // error frames, which drop with it. Sweep again.
        }
    });
    (relayed, ends_cut)
}

/// Splices a sibling target onto a cut OpenAI chat stream, so the client reads one
/// unbroken reply. Returns the stream to relay and the cut flag that decides how it ends.
///
/// For a zero-token cut (upstream returned headers but terminated before sending tokens),
/// the original prompt is dispatched transparently to sibling targets.
/// For a mid-stream cut with partial tokens sent, the first target with `continue_on_cut`
/// takes over with prefill.
fn resumed(stream: ChunkStream, cut: CutFlag, plan: Continuation) -> (ChunkStream, CutFlag) {
    let ends_cut: CutFlag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let out = Arc::clone(&ends_cut);
    let accounting = plan.accounting.clone();
    let relayed: ChunkStream = Box::pin(async_stream::stream! {
        let mut sent = SentText::default();
        let mut tail = StreamTail::default();
        // ROUTE-17: upstream error frames held back until the stream proves it
        // is an answer. Relayed verbatim they read as interrupted streaming;
        // withheld, a stream that is *only* errors counts as delivered-nothing
        // and the heal below re-asks the chain instead.
        let mut held_error: Vec<u8> = Vec::new();
        let mut first = stream;
        while let Some(chunk) = first.next().await {
            sent.feed(&chunk);
            if sent.text.is_empty() && chunk_is_error_only(&chunk) {
                held_error.extend_from_slice(&chunk);
                continue;
            }
            // Real bytes arrived after withheld errors: the upstream recovered
            // or the error was spurious — either way the held frames are noise
            // and drop rather than leapfrog the answer they preceded.
            held_error.clear();
            if let Some(piece) = tail.feed(&chunk) {
                yield piece;
            }
        }
        let was_cut = cut.load(std::sync::atomic::Ordering::SeqCst) || !sent.finished;
        // Whole-answer heal: the stream either closed cleanly having delivered
        // no usable answer (Case 0, AR-8 — 5687 characters of
        // `reasoning_content` and zero of `content` reached a client as a
        // readable 200), or it was cut before a single token crossed (Case 1).
        // Both re-ask the original body, so both run through `heal_reask` — a
        // bounded attempt sweep with credential rotation, cooldowns, breaker
        // accounting and the first-frame gate (ROUTE-18) — instead of the bare
        // per-target `post_chat` calls this replaces, which had none of it.
        //
        // The failed stream's end is still sitting in `tail`, unrelayed. That
        // is the point: a client stops at the first end frame it reads, so
        // relaying this one would put the sibling's answer past the end of
        // what the client is willing to read, and the heal would not be
        // visible.
        if (!cut.load(std::sync::atomic::Ordering::SeqCst) && sent.delivered_no_answer())
            || (was_cut && sent.text.is_empty())
        {
            if !cut.load(std::sync::atomic::Ordering::SeqCst) && sent.delivered_no_answer() {
                tracing::warn!("2xx stream finished with no usable answer; re-asking the chain");
            }
            let (mut heal, heal_cut) = heal_reask(&plan);
            while let Some(piece) = heal.next().await {
                yield piece;
            }
            // No sibling answered. Do not release the original stream's end: a
            // reader that sees its `[DONE]` calls this empty 200 a success. The
            // caller instead sees `ends_cut` and turns the body into a stream
            // error, which gives the caller a retryable failure rather than a
            // successful-looking completion with no answer.
            out.store(
                heal_cut.load(std::sync::atomic::Ordering::SeqCst),
                std::sync::atomic::Ordering::SeqCst,
            );
            return;
        }
        // Not a heal, so this stream's end is its own: the bytes the client reads
        // are exactly the upstream's, which is what keeps the healthy path
        // unchanged by any of the above.
        if let Some(piece) = tail.release() {
            yield piece;
        }
        if !was_cut {
            return;
        }

        // Case 2: Mid-stream cut with partial text already sent to the client.
        // Can only resume on targets that explicitly allow prefill continuation (`continue_on_cut`).
        // Tool-calling requests never resume: the prefill mechanism extends
        // `messages` with assistant text, which cannot carry a half-written
        // `tool_calls` argument stream — the sibling would answer a different
        // shape than the client is mid-way through parsing.
        let Some(target) = plan
            .targets
            .iter()
            .find(|t| t.continue_on_cut && !plan.tool_calling)
        else {
            out.store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        };
        let Some(prefill) = sent.resumable().map(str::to_owned) else {
            out.store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        };
        let Some(body) = resume_body(&plan.body, &prefill, &target.model) else {
            out.store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        };
        let canonical = CanonicalRequest::new(&target.model, body).with_stream(true);
        let (upstream, observation) = if let Some(accounting) = &accounting {
            let telemetry = crate::telemetry::start(&accounting.trace_id, &canonical);
            let observer = crate::telemetry::ObserveOnDrop::new(
                &accounting.state,
                telemetry.clone(),
            );
            let result = ar_route::dispatch_direct_observed(
                plan.exec.as_ref(),
                &target.provider,
                &canonical,
                telemetry,
            )
            .await;
            (result, observer.observe())
        } else {
            (
                plan.exec.post_chat(&target.provider, &canonical).await,
                crate::telemetry::ChainObservation::default(),
            )
        };
        let upstream = match upstream {
            Ok(upstream) if upstream.status.is_success() => upstream,
            _ => {
                out.store(true, std::sync::atomic::Ordering::SeqCst);
                return;
            }
        };
        if let Some(accounting) = &accounting {
            accounting.serving.replace(
                &target.provider,
                &target.model,
                1,
                observation,
            );
        }
        let mut second = upstream.stream;
        let mut second_sent = SentText::default();
        let mut held_error: Vec<u8> = Vec::new();
        while let Some(chunk) = second.next().await {
            second_sent.feed(&chunk);
            if second_sent.text.is_empty() && chunk_is_error_only(&chunk) {
                held_error.extend_from_slice(&chunk);
                continue;
            }
            held_error.clear();
            yield chunk;
        }
        if upstream.cut.load(std::sync::atomic::Ordering::SeqCst) || !second_sent.finished {
            out.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (relayed, ends_cut)
}

/// The wire shape the served provider's answer arrives in, when it has to be
/// re-spelled for `dialect`. `None` when it already is that shape, or when the
/// wire has no lift (Kiro, Clova, Custom and the rest relay their own framing).
///
/// A stream arrives as OpenAI SSE from the OpenAI wire, and from Bedrock and
/// GitLab, whose streams `ar_server::exec` re-spells on the way in. Anthropic,
/// Responses and Gemini streams are lifted by `reframe`. A whole Gemini reply is
/// rendered as OpenAI by `unwrap_response` before it gets here.
fn reframe_source(
    state: &AppState,
    served: Option<&ProviderId>,
    dialect: Dialect,
    stream: bool,
) -> Option<ar_registry::WireFormat> {
    use ar_registry::WireFormat;
    let served = served?;
    let wire = state
        .config
        .providers
        .iter()
        .find(|p| &p.id == served)?
        .wire_format;
    let source = match wire {
        WireFormat::Anthropic => WireFormat::Anthropic,
        WireFormat::OpenaiResponses => WireFormat::OpenaiResponses,
        WireFormat::Openai | WireFormat::Bedrock | WireFormat::Gitlab => WireFormat::Openai,
        // A streamed Gemini call is SSE of `GenerateContentResponse`s; a whole
        // reply is already rendered as OpenAI before it gets here.
        WireFormat::Gemini if stream => WireFormat::Gemini,
        WireFormat::Gemini => WireFormat::Openai,
        _ => return None,
    };
    let already = matches!(
        (source, dialect),
        (WireFormat::Openai, Dialect::OpenAi)
            | (WireFormat::Anthropic, Dialect::Anthropic)
            | (WireFormat::OpenaiResponses, Dialect::Responses)
            // A streamed Gemini call is already `GenerateContentResponse` SSE —
            // the one wire pair that needs no lift at all, which is also what
            // keeps `thought` parts and `thoughtSignature`s intact end to end.
            | (WireFormat::Gemini, Dialect::Gemini)
    );
    // A whole Gemini reply reaches here rendered as OpenAI by
    // `unwrap_response`, but `gemini_response_to_openai` rides the original
    // `parts`/`usageMetadata`/`finishReason` under `GEMINI_ORIGIN_KEY` so a
    // Gemini client can replay them. An OpenAI client must not see the
    // carrier, so the `(Openai, OpenAi)` passthrough is bypassed for exactly
    // this wire: `reply(OpenAi)` strips it.
    let strip_carrier = matches!(wire, WireFormat::Gemini)
        && !stream
        && matches!(dialect, Dialect::OpenAi);
    (!already || strip_carrier).then_some(source)
}

/// Swaps a streamed success's relay for its re-framed form. Runs before
/// [`account_stream`], so the usage tee reads the frames the client receives.
fn reframe_stream(
    outcome: &mut AttemptOutcome,
    dialect: Dialect,
    model: &str,
    source: ar_registry::WireFormat,
    namespaces: &ar_translate::ToolNamespaces,
) {
    let AttemptOutcome::Succeeded { upstream, .. } = outcome else {
        return;
    };
    let inner = std::mem::replace(&mut upstream.stream, Box::pin(futures::stream::empty()));
    upstream.stream = reframe::stream(inner, dialect, model, source, namespaces);
}

/// The buffered reply re-spelled in `dialect`, or `None` when the body is not a
/// completion in its source shape: an error object relays as it arrived.
fn reframed_body(
    dialect: Dialect,
    source: ar_registry::WireFormat,
    body: &[u8],
    namespaces: &ar_translate::ToolNamespaces,
) -> Option<Bytes> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let completion = reframe::completion(source, value)?;
    serde_json::to_vec(&reframe::reply_with_namespaces(
        dialect, completion, namespaces,
    ))
    .ok()
    .map(Bytes::from)
}

/// The continuation a streamed reply may take, when one is allowed. The first
/// later target on the chain that is marked `continue_on_cut` and speaks OpenAI
/// takes over. See [`Continuation`] for the conditions.
struct ContinuationInput<'a> {
    state: &'a AppState,
    plan: &'a RoutePlan,
    served: Option<&'a ProviderId>,
    dialect: Dialect,
    stream: bool,
    body: &'a Bytes,
    requested_model: &'a Strng,
    trace_id: &'a str,
    serving: Option<ServingAttribution>,
}

fn continuation_for(input: ContinuationInput<'_>) -> Option<Continuation> {
    let ContinuationInput {
        state,
        plan,
        served,
        dialect,
        stream,
        body,
        requested_model,
        trace_id,
        serving,
    } = input;
    if !stream || !matches!(dialect, Dialect::OpenAi) {
        return None;
    }
    let served = served?;
    let openai = |id: &ProviderId| {
        state
            .config
            .providers
            .iter()
            .any(|p| &p.id == id && matches!(p.wire_format, ar_registry::WireFormat::Openai))
    };
    if !openai(served) {
        return None;
    }
    let remaining = plan
        .chain
        .iter()
        .skip_while(|t| &t.provider != served)
        .skip(1)
        .filter(|t| openai(&t.provider));
    let targets: Vec<ContinuationTarget> = remaining
        .clone()
        .map(|t| {
            let continue_on_cut = state
                .config
                .providers
                .iter()
                .any(|p| p.id == t.provider && p.continue_on_cut);
            ContinuationTarget {
                provider: t.provider.clone(),
                model: t.model.clone(),
                continue_on_cut,
            }
        })
        .collect();
    if targets.is_empty() {
        return None;
    }
    // The same per-combo first-byte override the deferred path applies
    // (`max_ttft_ms`), so a heal sweep judges its siblings under the policy
    // the combo declared rather than the router default.
    let mut resilience_cfg = state.config.resilience;
    if let Some(ms) = plan.max_ttft_ms.filter(|ms| *ms > 0) {
        // `max_ttft_ms` is the client's patience budget, not a hang licence:
        // the first-byte gate is clamped to FIRST_BYTE_HANG_CAP so a dead-by-
        // hang leg cannot stall the chain for the full TTFT window per attempt.
        resilience_cfg.first_byte_window =
            Duration::from_millis(u64::from(ms)).min(ar_route::FIRST_BYTE_HANG_CAP);
    }
    Some(Continuation {
        exec: Arc::clone(&state.exec),
        body: body.clone(),
        targets,
        chain: remaining.cloned().collect(),
        resilience: Arc::clone(&state.resilience),
        lkgp: Arc::clone(&state.lkgp),
        max_attempts: plan.max_attempts.unwrap_or(0),
        resilience_cfg,
        deadline_budget: state.config.stream_deadline(requested_model.as_ref()),
        requested_model: requested_model.clone(),
        tool_calling: request_uses_tools(body),
        accounting: serving.map(|serving| ContinuationAccounting {
            state: state.clone(),
            trace_id: trace_id.to_owned(),
            serving,
        }),
    })
}

/// Where a stream cut after its headers is written: the usage ledger, and the
/// client key that asked. With no ledger, nothing is written.
#[derive(Clone, Default)]
struct FailureSink {
    ledger: Option<Arc<std::sync::Mutex<ar_tokens::Ledger>>>,
    key_id: String,
}

impl FailureSink {
    /// A sink that writes nothing.
    fn none() -> Self {
        Self::default()
    }
}

/// Logs a streamed reply that was cut after its headers, when the body is dropped.
///
/// Written on drop, so a clean finish and a client that goes away both write
/// nothing: only a body the upstream broke is a failed request.
struct CutRecord {
    sink: FailureSink,
    /// The provider whose body was cut.
    provider: String,
    model: String,
    cut: CutFlag,
}

impl Drop for CutRecord {
    fn drop(&mut self) {
        if !self.cut.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let Some(ledger) = self.sink.ledger.as_ref() else {
            return;
        };
        if let Err(e) = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_failure(
                &self.sink.key_id,
                &self.provider,
                &self.model,
                502,
                "upstream stream cut after its headers",
                epoch_now(),
            )
        {
            // A log write must not turn a cut stream into a different failure.
            tracing::warn!(error = %e, "failure log write failed");
        }
    }
}

/// Keeps `guard` alive for as long as `stream` is read, so it drops with the body.
fn guarded<G: Send + 'static>(stream: ChunkStream, guard: G) -> ChunkStream {
    Box::pin(async_stream::stream! {
        let _guard = guard;
        let mut stream = stream;
        while let Some(chunk) = stream.next().await {
            yield chunk;
        }
    })
}

struct Stages {
    /// The applied `x-ar-compression` value, echoed on the response.
    compression: String,
    /// The cache verdict this request earned, header and all.
    cache_state: CacheState,
    /// The key a non-streaming request was looked up under, when it had one.
    cache_key: Option<CacheKey>,
    /// The `provider/model` the plan named first. A reply is stored only when
    /// that target served it, so a fallback's reply never sits under the winner's
    /// key (K4). `None` when the request had no chain.
    planned_target: Option<String>,
    /// The cache itself, when one is configured.
    cache: Option<Arc<Cache>>,
    /// The model the client named, for [`MODEL_HEADER`]. Carried rather than
    /// a sixth parameter because `decorate` is the one emit point and the
    /// request's own spelling is the one a client comparing headers to its
    /// request can recognize.
    model: Strng,
    /// What the cache-control headers asked for, for the one store the relay
    /// makes. Rides here for the same reason the model does: the tee is
    /// `decorate`'s to call and the parsing is the handler's to do once.
    cache_control: CacheControl,
    /// What the request spent and how long it took, for the `x-ar-*` accounting
    /// headers.
    ///
    /// Carried here rather than recomputed in [`decorate`] because the emit
    /// point has no clock and no body: the arithmetic happens once, where the
    /// measurement is taken.
    meta: ResponseMeta,
    /// Where a stream cut after its headers is logged. Empty where no client key
    /// is in scope, so nothing is written.
    failures: FailureSink,
    /// The second target a cut OpenAI chat reply may resume on, when one is allowed.
    continuation: Option<Continuation>,
    /// The request carried an `x-ar-session` the bound refused, so the decision
    /// header can say the pin was dropped rather than merely absent.
    session_rejected: bool,
}

/// The cache key for a canonical request: `blake3(tenant | served | body)`.
///
/// `served` is the `provider/model` that will answer, not the client alias (K4).
///
/// `ar_cache::key::request_key` is the `docs/04` key. The tenant is the client
/// key the gate authenticated, or `anonymous` on an ungated gateway. A single
/// shared tenant let one client's cached reply answer another client's identical
/// request, and the hit skipped the second client's spend record.
/// `None` for a body that is not JSON, which the translator has already refused
/// before this runs, so the arm is unreachable rather than a guess.
fn request_key(
    canonical: &CanonicalRequest,
    served: &str,
    tenant: &str,
    caller_key: Option<&str>,
    dialect: Dialect,
) -> Option<CacheKey> {
    let body = serde_json::from_slice::<serde_json::Value>(&canonical.body).ok()?;
    // A stored reply is in the client's dialect once re-framed, so each dialect
    // keeps its own namespace: an OpenAI client never replays an Anthropic body.
    let tenant = format!("{tenant}/{}", dialect.route());
    Some(ar_cache::key::request_key_with(
        &tenant, served, &body, caller_key,
    ))
}

/// K4: whether a reply may be stored under the planned winner's key.
///
/// Only the planned winner's reply is kept. A fallback's reply stored under the
/// winner's key would replay for the whole TTL after the winner recovered. A
/// request with no planned target has no winner to be wrong about, so its reply
/// is kept as it always was.
fn storable_reply(planned: Option<&str>, served: &str) -> bool {
    planned.is_none_or(|planned| planned == served)
}

/// The cache-control headers one request carried, as the dispatch needs them.
///
/// Both spellings are read on every field, native first then the reference's
/// alias — the same precedence the compression header established in wave A: a
/// client configured against either gateway sends something this server
/// answers, and a client sending both gets its native word.
#[derive(Clone, Debug, Default)]
struct CacheControl {
    /// `no-cache: true` — the both-sides kill. No lookup, no store, and the
    /// verdict reads `bypass` because that is what happened.
    no_cache: bool,
    /// `cache-no-store: true` — the write-side kill. The lookup still runs.
    no_store: bool,
    /// The caller's key segment, folded into the digest on both sides.
    key: Option<Strng>,
    /// The caller-requested TTL, already normalized to a `Duration`. The
    /// policy's ceiling still wins at store time.
    ttl: Option<Duration>,
}

impl CacheControl {
    /// Reads the four fields off the request headers.
    ///
    /// Grammar decisions are the reference's, not ours: the two boolean
    /// fields match the exact string `true` after ASCII case folding, and an
    /// unparseable or non-positive TTL is "no opinion" rather than a 400 — a
    /// cache hint is advisory, and refusing a request over one would make a
    /// misconfigured client's cache control into an availability problem.
    fn read(headers: &HeaderMap) -> Self {
        fn pair<'a>(headers: &'a HeaderMap, native: &str, alias: &str) -> Option<&'a str> {
            [native, alias]
                .into_iter()
                .find_map(|name| headers.get(name).and_then(|v| v.to_str().ok()))
                .map(str::trim)
                .filter(|v| !v.is_empty())
        }
        let is_true = |native: &str, alias: &str| {
            pair(headers, native, alias).is_some_and(|v| v.eq_ignore_ascii_case("true"))
        };
        let ttl = pair(headers, CACHE_TTL_HEADER, CACHE_TTL_HEADER_ALIAS)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .map(|v| {
                // The reference's heuristic: over 100_000 is milliseconds as
                // written, anything else is seconds.
                let millis = if v > 100_000 { v } else { v * 1_000 };
                Duration::from_millis(millis)
            });
        Self {
            no_cache: is_true(NO_CACHE_HEADER, NO_CACHE_HEADER_ALIAS),
            no_store: is_true(NO_STORE_HEADER, NO_STORE_HEADER_ALIAS),
            key: pair(headers, CACHE_KEY_HEADER, CACHE_KEY_HEADER_ALIAS).map(Strng::from),
            ttl,
        }
    }
}

/// Why a request could not be routed.
///
/// Its own enum rather than a `Response` so [`resolve`] can hand back a
/// `Result<RoutePlan, RouteReject>` without a 128-byte error arm; the caller turns
/// the reason into a 400. One enum rather than a `String` so a new rejection
/// cannot be written by accident as a bare sentence — and there is exactly one
/// today, which is the point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RouteReject {
    /// The request `model` names no configured combo. Carries the 400 text, which
    /// lists the ids that do exist.
    UnknownModel(String),
}

/// What one request resolved to: the dispatch chain, and the strategy that chose
/// it.
///
/// They travel together because `x-ar-decision` names the strategy, and a combo's
/// strategy is not the server's — `config.yaml`'s `cheap` is `cost-optimized`
/// while `default` is `lkgp`. The combo's `compression:` step rides along for
/// the same reason: compression is per-combo, and a client asking for `cheap`
/// must not inherit `default`'s engine. The chain carries the combo's `pool:`
/// bench at its tail for the third: that is this combo's failover depth, not
/// another combo's.
/// `Clone` rather than a borrow so the caller can hold the plan while the `&state`
/// it was resolved from is also on the stack; the struct is three fields, one of
/// them a `Vec` of small targets.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RoutePlan {
    /// Targets to try, winner first. Each carries the model that target
    /// serves, because a pool entry like `kilocode/deepseek-v4-flash` is a
    /// provider *and* a model: a chain of bare providers sends the combo id
    /// three times and never reaches the provider's own spelling.
    pub(crate) chain: Vec<ChainTarget>,
    pub(crate) strategy: Strategy,
    /// The resolved combo's compression setting, if it declared one.
    compression: Option<Step>,
    /// The `fusion` judge to synthesize the panel with, when the combo named
    /// one. `None` is the reference's own default and means the panel answers.
    judge: Option<ProviderId>,
    /// The resolved combo's per-combo dispatch cap (AR-3). `None` means the
    /// global [`ar_route::MAX_ATTEMPTS`], which is every combo written before
    /// the field existed.
    max_attempts: Option<usize>,
    /// The resolved combo's streamed first-byte budget in milliseconds.
    /// `None`/`0` leaves `AttemptResilience::first_byte_window` at its build
    /// default for this request's attempts.
    max_ttft_ms: Option<u32>,
}

/// Checks the credential when an [`crate::keys::AuthGate`] is configured, and
/// reports which key passed it.
///
/// No gate means no check, which is only safe because the same configuration
/// binds loopback-only — see [`crate::app::bind_addr`]. The two decisions live in
/// one struct on purpose: "no auth" and "public bind" must never be settable
/// independently.
///
/// `Ok(Some(key_id))` is a request a verified key is spending its own budget on;
/// `Ok(None)` is anonymous — the usage ledger writes those two apart, because a
/// server with no gate that recorded under the same id as a verified request
/// would read them as one. `Err` is the 401 to send: the body is built here
/// rather than at the call site so there is one place that knows a refused
/// credential is `code: invalid_api_key` — the OpenAI-compatible spelling a
/// client branches on — with a `reason` that separates "you sent nothing" from
/// "what you sent is wrong" without either reaching the client verbatim.
///
/// The 401 rides in a `Box` because the happy path is a zero-length `Option` and
/// a `Response` is wide; keeping the error arm a pointer keeps the check
/// allocation-free until it actually fires, which is the design the old
/// `Option<Response>` return was earning and the result's own comment refused.
///
/// The reason is never the token, for the reason in [`crate::keys`]: this
/// response is a cacheable 401 a browser may keep.
pub(crate) fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
) -> Result<Option<String>, Box<Response>> {
    // `path` is only read when a gate exists, which is the only case where a
    // tokenized-alias URL can carry a credential at all.
    let Some(gate) = state.auth.as_deref() else {
        return Ok(None);
    };
    // Resolved and checked once, and the mode decides what a refusal means — so
    // the matrix and the policy cannot drift into two answers for one request.
    match gate.authorize((headers, path), state.auth_mode) {
        Ok(key_id) => Ok(key_id),
        Err(reason) => Err(Box::new(error_because(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "credential_rejected",
            &reason,
        ))),
    }
}
/// Reads `x-ar-session` under the configured byte bound.
///
/// Returns the session id and whether a present-but-invalid value was dropped.
/// The bound is bytes of printable ASCII (`0x21..=0x7E`): an over-long or
/// non-printable value is ignored as if the header were absent — no pin, and
/// `session_rejected` lets the decision header say so — because a session id
/// is a routing hint, and refusing a request over one would let a client typo
/// cost a whole turn. Never a 400.
pub(crate) fn session_header(headers: &HeaderMap, max_len: usize) -> (Option<Strng>, bool) {
    let Some(value) = headers.get(SESSION_HEADER) else {
        return (None, false);
    };
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return (None, false);
    }
    // Byte-level, not `to_str`: obs-text (0x80..=0xFF) is a legal header byte
    // but not a legal session id, and `to_str` failing would report the value
    // as absent rather than rejected.
    let valid = bytes.len() <= max_len && bytes.iter().all(|b| (0x21..=0x7e).contains(b));
    if !valid {
        return (None, true);
    }
    match value.to_str() {
        // Every byte is printable ASCII, so `to_str` cannot fail here.
        Ok(id) => (Some(Strng::from(id.to_owned())), false),
        Err(_) => (None, true),
    }
}

/// The 415 for a body that is not JSON, or `None` when it is.
///
/// RFC 9110 §8.3: the media type is the client's own statement of the body's
/// shape, and every one of these routes parses JSON. A `text/plain` body that
/// reached the translator would be reported as a 400 about JSON syntax, which
/// sends an operator to the wrong place entirely.
///
/// `application/json; charset=utf-8` is accepted — the parameter is not a
/// different media type — and an absent `Content-Type` is refused, because "I
/// did not say" is not "I said JSON" and the reference gateway refuses it too
/// (`chat/completions/route.ts:105-118`).
///
/// Ponytail: no `Content-Encoding` check. A gzipped body is one this server cannot
/// translate either way, and it arrives as the translator's 400 rather than a 415
/// dressed up as a different error.
pub(crate) fn require_json(headers: &HeaderMap) -> Option<Response> {
    let ok = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or(v).trim())
        .is_some_and(|essence| essence.eq_ignore_ascii_case("application/json"));
    if ok {
        return None;
    }
    Some(error_because(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_media_type",
        "content_type_not_json",
        "this route accepts `application/json`; the request declared a different or absent Content-Type",
    ))
}

/// Whether the body states `stream` at all.
///
/// The distinction the `Accept` rule turns on: a client that said `false` has
/// answered, and a client that said nothing has not. Parsed from the raw bytes
/// rather than from [`CanonicalRequest::stream`], because by the time the
/// canonical request exists the two cases are the same `false`.
///
/// An explicit `null` counts as not declared: it is what a client that builds its
/// body programmatically sends for "unset", and reading it as a declaration would
/// refuse the `Accept` opt-in to a client that never opted out of it.
///
/// Ponytail: a whole-body `Value` parse for one boolean, on a path that only runs
/// when `Accept` already named SSE. `serde_json` has no partial-parse API, and a
/// hand-rolled scan for `"stream"` would be a second JSON parser.
fn declares_stream(body: &Bytes) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("stream").cloned())
        .is_some_and(|s| !s.is_null())
}

/// Whether `Accept` names SSE and does not also name JSON.
///
/// `text/event-stream` *and* `application/json` together is the OpenAI and Vercel
/// AI SDK non-stream signature — `doGenerate()` sends exactly that pair and
/// parses the response as JSON — so a request naming both is a JSON request. The
/// reference gateway's rule, and the reason a naive `contains("text/event-stream")`
/// streams a client that cannot read the stream it asked for
/// (`open-sse/utils/aiSdkCompat.ts:95-141`).
///
/// A `*/*` wildcard stays non-streaming too: `curl` sends it by default and means
/// "anything", and streaming a `curl -d …` is how a plain invocation ends up
/// printing SSE frames to a terminal that expected one object.
fn accept_forces_stream(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let accept = accept.to_ascii_lowercase();
    accept.contains("text/event-stream") && !accept.contains("application/json")
}

/// Resolves the request `model` into a [`RoutePlan`].
///
/// Three cases, in this order:
///
/// * an `auto/*` alias, scored by `ar_route::simulate_route` over the default
///   combo's candidates;
/// * a configured combo id;
/// * no combo table at all — the environment path, where the flat provider list
///   is the chain and `model` names a provider rather than a combo.
///
/// An unknown name with a combo table present is a 400 that lists what exists.
/// Silently falling back to the default chain is the defect this fixes: a client
/// asking for `gpt-4o` when the server serves `cheap` got `cheap`'s answer and
/// no way to know.
pub(crate) fn resolve(
    state: &AppState,
    canonical: &CanonicalRequest,
) -> Result<RoutePlan, RouteReject> {
    // Refresh the dispatch-URL table the quota-boundary fallback reads. A
    // `custom_providers` node carries no `providerQuirks.json` row of its
    // own, so a quota verdict on `nvidia-alt` inherits
    // `integrate.api.nvidia.com`'s `rolling_24h` through this map — the
    // attempt loop knows the provider id, never the URL. Idempotent per
    // provider, and re-run per request so a hot-reloaded config's new rows
    // are seen without a reseed hook.
    for p in &state.config.providers {
        state.resilience.mark_dispatch_url(p.id.as_str(), &p.base_url);
    }
    let model = canonical.model.as_ref();

    if let Some(chain) = auto_chain(state, model) {
        return Ok(RoutePlan {
            chain,
            strategy: state.config.strategy,
            compression: state.config.default_compression(),
            judge: None,
            max_attempts: None,
            max_ttft_ms: None,
        });
    }

    match state.config.default_combo() {
        // A combo table is authoritative: a model that is not one of its ids is
        // a client error, not a hint.
        DefaultChain::Combo(_) => match state.config.combo(model) {
            Some(combo) => {
                // A combo whose *strategy* is an `auto/*` family name routes
                // through the virtual factory over its own targets — the same
                // sixteen-factor score the `auto/*` *model* name uses. Before
                // this, the two parsers disagreed about the name
                // (`ar-config` said `Auto`, `ar-route` said `Deferred`), the
                // server used the router's answer, and every request through
                // such a combo answered 501 naming a strategy this build
                // ships.
                let chain = match combo.strategy {
                    Strategy::Auto(variant) => auto_chain_over(state, combo, variant)
                        .unwrap_or_else(|| {
                            chain(state, combo, canonical.session.as_deref(), model)
                        }),
                    _ => chain(state, combo, canonical.session.as_deref(), model),
                };
                Ok(RoutePlan {
                    chain,
                    strategy: combo.strategy,
                    compression: combo.compression,
                    judge: judge(state, combo),
                    max_attempts: combo.max_attempts,
                    max_ttft_ms: combo.max_ttft_ms,
                })
            }
            None => Err(RouteReject::UnknownModel(unknown_model(
                model,
                &state.config.combo_ids(),
            ))),
        },
        DefaultChain::Flat => Ok(RoutePlan {
            chain: order(
                state,
                state.config.strategy,
                state.config.candidates(None),
                canonical.session.as_deref(),
                model,
                RouteGate::open(),
            ),
            strategy: state.config.strategy,
            compression: None,
            judge: None,
            max_attempts: None,
            max_ttft_ms: None,
        }),
    }
}

/// Records what a request measured about the target that served it.
///
/// Two numbers, both from the request itself: whether the target succeeded,
/// and how long the request took. The success share is a running average per
/// target, so one failure does not erase a hundred successes and one success
/// does not erase a hundred failures.
///
/// The inverse-latency factor is `1.0` for an instant answer and `0.0` for
/// the slowest answer the target has produced, so the scale is relative: a
/// target that answers in 50 ms is `1.0` until something beats it.
fn observe_target_outcome(outcome: &AttemptOutcome, chain: &[ChainTarget], elapsed: Duration) {
    let (Some(provider), Some(model)) = (outcome.provider(), outcome.serving_model()) else {
        return;
    };
    let Some(target) = chain
        .iter()
        .find(|t| t.provider.as_str() == provider.as_str() && t.model.as_ref() == model)
    else {
        return;
    };
    let candidate = ar_route::Candidate::new(target.provider.clone(), target.model.as_ref());
    let loads = ar_route::TargetLoads::global();
    let previous = loads.load(&candidate);
    let succeeded = matches!(outcome, AttemptOutcome::Succeeded { .. });
    // The running success share: the previous share weighted by the requests
    // behind it is not tracked, so this is a bounded update — the previous
    // share moves a quarter of the way toward the new observation. It is a
    // smoothed signal, not an exact count, and the point is to distinguish a
    // target that keeps failing from one that mostly works.
    let observed = if succeeded { 1.0 } else { 0.0 };
    let reliability = match previous.reliability {
        Some(share) => (share * 3.0 + observed) / 4.0,
        None => observed,
    };
    // Latency factor using inverse-latency shape (1.0 at 0ms, 0.5 at 1000ms),
    // smoothed via 75/25 EWMA to avoid noise swings while decaying on slow responses.
    let millis = elapsed.as_millis() as f64;
    let current_inv = if millis <= 0.0 {
        1.0
    } else {
        1.0 / (1.0 + millis / 1000.0)
    };
    let latency_inv = match previous.latency_inv {
        Some(prev) => (prev * 0.75 + current_inv * 0.25).clamp(0.0, 1.0),
        None => current_inv,
    };
    loads.observe_outcome(&candidate, reliability, latency_inv);
}

/// The `fusion` combo's judge provider, when it named one.
///
/// A `provider/model` string whose provider serves the synthesis. Resolved at
/// config load (a dangling judge name is a load-time error there), so this is a
/// lookup, not a parse. `None` on any non-fusion combo: a judge is a fusion
/// concept and silently honouring one elsewhere would be a second dispatch
/// nobody asked for.
fn judge(state: &AppState, combo: &RouteCombo) -> Option<ProviderId> {
    if combo.strategy != Strategy::Fusion {
        return None;
    }
    let judge = combo.judge_model.as_deref()?;
    let provider = judge
        .split_once('/')
        .map_or(judge, |(provider, _)| provider);
    state
        .config
        .providers
        .iter()
        .find(|p| p.id.as_str() == provider && p.is_dispatchable())
        .map(|p| p.id.clone())
}

/// Winner-first chain over the combo's targets, then its `pool:` bench.
///
/// The order is the contract (audit F-HIGH-2, `docs/04` §route): `pick` sees
/// the targets alone, so a cheaper bench entry cannot win a healthy request, and
/// the bench is appended afterwards where the existing attempt loop already
/// knows how to walk it. Nothing here scores a pool entry or reorders the
/// targets — a pool widens *what is tried after a failure*, which is the whole
/// difference between the 2 targets and the 7 candidates the live `primary-free`
/// combo declares.
///
/// A pool entry already in the chain is skipped — deduplicated on the
/// `(provider, model)` pair, which is the unit dispatch, cooldowns and
/// lockouts are all keyed on. Deduplicating on the provider alone was a
/// silent floor-deleter on single-provider configs: with every target on
/// `nvidia`, a `pool:` bench naming a second nvidia model never entered the
/// chain, so a locked head produced `chain_throttled` with `attempts=0`
/// while the bench model was healthy (observed live 2026-12-18).
fn chain(
    state: &AppState,
    combo: &RouteCombo,
    session: Option<&str>,
    model: &str,
) -> Vec<ChainTarget> {
    let gate = combo_gate(combo);
    let mut chain = order(
        state,
        combo.strategy,
        state.config.candidates(Some(combo)),
        session,
        model,
        gate,
    );
    for target in state.config.pool(combo) {
        // The bench is a failover lane, not an exemption from the gate: a
        // `free_only`/`zdr` combo that admitted a paid pool entry would
        // route around the very rule it declared.
        if !gate.admit(&Candidate::new(
            target.provider.clone(),
            target.model.as_str(),
        )) {
            continue;
        }
        if !chain.iter().any(|t| {
            t.provider == target.provider && &*t.model == target.model.as_str()
        }) {
            chain.push(
                ChainTarget::new(target.provider.clone(), Strng::from(target.model.as_str()))
                    .with_role(ar_route::ChainTargetRole::Pool),
            );
        }
    }
    chain
}

/// The [`RouteGate`] a combo's `free_only:`/`privacy_tier:` fields compose.
///
/// `RouteGate::open()` when neither is set — the permissive lane every combo
/// written before EXEC-05 routes under, so the gate is a no-op by default
/// rather than a second code path.
fn combo_gate(combo: &RouteCombo) -> RouteGate {
    RouteGate {
        privacy: combo.privacy_tier.unwrap_or_default(),
        cost: if combo.free_only {
            CostCeiling::Zero
        } else {
            CostCeiling::Any
        },
    }
}

/// `pick`, then the rest of the candidates in config order.
///
/// The candidate list may carry several models on one provider, so the chain is
/// deduplicated: attempting the same provider twice with a different model
/// spelling is a second round trip to an endpoint that already refused this
/// request shape.
fn order(
    state: &AppState,
    strategy: Strategy,
    mut candidates: Vec<Candidate>,
    session: Option<&str>,
    model: &str,
    gate: RouteGate,
) -> Vec<ChainTarget> {
    if candidates.is_empty() {
        return Vec::new();
    }
    // `cache-optimized` ranks on the cached prefix each candidate carries, and
    // before this nothing set it: the builder had no production caller, so every
    // candidate carried 0 and the strategy quietly ranked as its own fallback
    // (`by_affinity` on a zero best). The count is what this session's *last*
    // reply from that `provider:model` reported — the signal the usage path
    // already reads for the ledger, recorded rather than dropped. It rides the
    // candidate rather than the request because the winner is a provider, and
    // two candidates on one provider cache their prefixes apart.
    if let Some(session) = session {
        for c in &mut candidates {
            let tokens = state.prefixes.cached_prefix(session, &c.provider, &c.model);
            if tokens > 0 {
                c.cached_prefix_tokens = tokens;
            }
        }
    }
    // The session and the model are what the pin-shaped strategies rank on:
    // `lkgp` reads the pin this server wrote for the last provider that
    // served the session, and the two affinity strategies hash the pair into
    // an HRW key. Passing `None` for the session — as this did — made all
    // three unreachable on the request path while their unit tests still
    // passed, because the unit tests call `pick` directly with a session.
    // `pick_filtered` is the model-scoped entry point *with* the pre-dispatch
    // gate: `Resilience::is_cooling_for` is exactly the "is this candidate
    // unusable right now?" predicate `strategy.rs` documents as `skip`'s
    // intended argument, and its read-only probe beside it.
    //
    // This is the seam the whole lockout design was written for. Until now the
    // call site passed the ungated `pick_for_model`, so a cooling or retired
    // `provider:model` could win `priority` and then cost the attempt loop a
    // round trip to discover it was already known dead — which is how
    // `kilocode`'s 401s became 555 refused requests at the head of
    // `quick-stack`. The gate is per-`(provider, model)`, never per-provider:
    // a cooling key must not strand a sibling model on the same provider,
    // because key cycling is what the credential layer rotates on.
    //
    // The breaker half reads `breaker_state`, the *read-only* twin of
    // `is_usable`, and that is load-bearing rather than tidy: `is_usable`
    // spends a half-open probe, and this closure runs once per candidate on
    // every request. A provider whose breaker has just flipped to HalfOpen
    // would have its single probe spent here, by the routing filter, before
    // the attempt loop could dispatch anything with it — the loop's own
    // `is_usable` would then see an empty budget, refuse the target, and
    // record neither a success nor a failure, leaving the breaker half-open
    // with no probe and the provider out of rotation until a restart.
    // `Closed` and `HalfOpen` both pass the filter; the probe belongs to the
    // loop that spends it.
    let skip = |c: &Candidate| {
        let provider = c.provider.as_str();
        // A model lock inside its half-open probe window passes the filter on
        // the read-only twin — the attempt loop's `spend_model_probe` is what
        // actually charges the probe, and it re-verifies admissibility
        // atomically at dispatch.
        (state.resilience.is_cooling_for(provider, &c.model)
            && !state.resilience.model_lock_probe_open(provider, &c.model))
            || state.resilience.breaker_state(provider) != BreakerState::Closed
    };

    // The gate has to reach the *chain*, not only the winner. `build_chain`
    // rebuilds a fallback list from the whole candidate slice, so returning the
    // picked provider alone would put the skipped target straight back into
    // the chain as a fallback — the head would be gone and the same round trip
    // would still be spent one slot later. So the chain is built from the
    // filtered slice, and the pool entries (which `candidates` never carried)
    // are appended by the caller as before.
    // The admission gate rides the same `skip` seam as the cooling gate: a
    // `free_only`/`zdr` combo removes inadmissible candidates *before*
    // ranking, so no strategy — including `priority` — can pick a paid or
    // non-zdr leg, and the fallback chain `build_chain` emits is gated too.
    let gated = |c: &Candidate| skip(c) || gate.skip(c);
    let any_cooling_free = candidates.iter().any(|c| !skip(c));
    let usable: Vec<Candidate> = candidates.iter().filter(|c| !gated(c)).cloned().collect();
    if usable.is_empty() {
        if !any_cooling_free {
            // Nothing is dispatchable. The attempt loop's own breaker refusal is
            // the honest answer, and it reports `earliest_skipped`; handing it an
            // empty chain would make it 500 instead.
            return candidates.iter().map(target_of).collect();
        }
        // Every cooling-free candidate failed the admission gate: the combo's
        // `$0`/`zdr` lane is exhausted. An empty chain is the explicit
        // `NoCandidates` answer — the attempt loop aborts 503 rather than
        // dispatching a paid or non-zdr leg the gate exists to refuse.
        return Vec::new();
    }
    match pick_filtered(
        strategy,
        session,
        model,
        &usable,
        &state.rr,
        Some(&state.lkgp),
        &|c: &Candidate| gate.skip(c),
    ) {
        Ok(picked) => build_chain(&picked, &usable),
        Err(e) => {
            // `pick` refuses an empty list, which is checked above; anything else
            // is a strategy this build has not implemented yet. Config order is
            // the documented fallback rather than a 500.
            tracing::warn!(error = %e, strategy = %strategy, "no strategy winner; falling back to config order");
            usable.iter().map(target_of).collect()
        }
    }
}

/// Winner-first fallback chain.
fn build_chain(picked: &ProviderId, candidates: &[Candidate]) -> Vec<ChainTarget> {
    // The winner's own (provider, model) pair is what this chain leads with;
    // every other candidate stays a fallback. A provider excluded wholesale
    // would strand a combo pairing two models on one multi-key provider —
    // a sibling model is a different failure domain under key cycling.
    let winner = candidates.iter().find(|c| c.provider == *picked);
    let mut chain = candidates
        .iter()
        .filter(|c| !matches!(winner, Some(w) if c.provider == w.provider && c.model == w.model))
        .map(target_of)
        .collect::<Vec<_>>();
    // The winner leads even when no candidate matches it (`pick` only ever
    // returns one of them, so this is the empty-list guard rather than a branch).
    chain.insert(
        0,
        winner.map_or_else(
            || ChainTarget::new(picked.clone(), Strng::from(picked.as_str())),
            target_of,
        ),
    );
    // The failure domain is the credential, not the provider: a combo pairing
    // two models on one multi-key provider must keep both targets, or its
    // "fallback chain" is the winner alone and a single 429 ends the request
    // with nothing left to fail over to. Only a duplicated (provider, model)
    // row — the same pair listed twice — collapses.
    chain.dedup_by(|a, b| a.provider == b.provider && a.model == b.model);
    chain
}

/// One candidate as a chain entry: the provider, and the model that provider
/// serves it under.
fn target_of(c: &Candidate) -> ChainTarget {
    ChainTarget::new(c.provider.clone(), c.model.clone())
}

/// A target the per-target budget refused.
///
/// Only the name is carried: the refusal message names the models and never
/// the amounts, so the ceilings and the spend would be dead state.
#[derive(Debug, Clone)]
struct RefusedTarget {
    /// The `provider/model` that was refused.
    target: String,
}

/// Splits the chain into the targets that may serve and the ones that may not.
///
/// A target with no `model_tokens:` entry is always kept: the per-target arm
/// constrains only the targets it names, and the key-wide arm above governs
/// everything else.
///
/// A target with an entry is kept while its spend is under its own ceiling,
/// and dropped once it is not. The chain therefore *fails over* rather than
/// dying: a model that has spent its budget hands the request to a sibling
/// that has not, which is the whole point of naming a budget per model.
///
/// The spend compared is the windowed figure when the key's row names a
/// window, and the cumulative figure otherwise — the same window the key-wide
/// arm uses, so the two cannot disagree about which spend is in force.
///
/// The ceiling is read from the row the scope selects, exactly as the key-wide
/// arm's is: a row scoped to one combo governs the targets that combo routes
/// to and no others, and each named ceiling is still measured against that
/// target's own spend.
fn filter_by_target_budget(
    policy: &crate::policy::Policy,
    key_id: &str,
    asked: &str,
    chain: &[ChainTarget],
    breakdown: &ar_tokens::SpendBreakdown,
) -> (Vec<ChainTarget>, Vec<RefusedTarget>) {
    let windowed = policy.spend_window(key_id, asked).is_some();
    let mut kept = Vec::with_capacity(chain.len());
    let mut refused = Vec::new();
    for target in chain {
        let name = format!("{}/{}", target.provider.as_str(), target.model);
        let Some(cap) = policy.target_cap(key_id, asked, &name) else {
            kept.push(target.clone());
            continue;
        };
        let spend = breakdown.target(target.provider.as_str(), target.model.as_ref());
        let spent = if windowed {
            spend.windowed.tokens
        } else {
            spend.total.tokens
        };
        if spent >= cap {
            refused.push(RefusedTarget { target: name });
        } else {
            kept.push(target.clone());
        }
    }
    (kept, refused)
}

/// The refusal message for a chain whose every target is over its own budget.
///
/// Names the models, never the amounts: the operator knows their own numbers,
/// and a header log does not need them.
fn target_cap_message(refused: &[RefusedTarget]) -> String {
    let names: Vec<&str> = refused.iter().map(|r| r.target.as_str()).collect();
    format!(
        "every model this key may use has reached its own token ceiling: {}",
        names.join(", ")
    )
}

/// The candidates a request may dispatch to, with the per-target budget
/// applied.
///
/// The `fusion` and `pipeline` strategies do not walk the chain, so they do
/// not reach the chain filter; this is their equivalent. It reads the ledger
/// once and drops the candidates whose own budget is spent.
///
/// `Err` is the refusal: every candidate was over budget, so there is nothing
/// left to dispatch to. `Ok` with an empty list is the same fact, so it is
/// refused here rather than reaching a dispatch that would fail anyway.
///
/// The refusal is boxed because an `axum` `Response` is a wide value and
/// `Result` carries the error inline.
fn budget_filtered_candidates(
    state: &AppState,
    key_id: &str,
    asked: &str,
    candidates: &[ar_route::Candidate],
) -> Result<Vec<ar_route::Candidate>, Box<Response>> {
    let Some(ledger) = state.ledger.as_ref() else {
        return Ok(candidates.to_vec());
    };
    // A key with no per-target ceiling is never filtered: the arm is opt-in,
    // and reading the ledger for it would be a cost for nothing. The check is
    // against the row the scope selects, so a row scoped to another combo
    // leaves this request unfiltered.
    if state.policy.spend_window(key_id, asked).is_none()
        && !state.policy.has_target_caps(key_id, asked)
    {
        return Ok(candidates.to_vec());
    }
    let window = state.policy.spend_window(key_id, asked);
    let since = window.map(|w| epoch_now().saturating_sub(w.as_secs() as i64));
    let breakdown = {
        let guard = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.spend_breakdown(key_id, since)
    };
    let breakdown = match breakdown {
        Ok(breakdown) => breakdown,
        Err(e) => {
            tracing::warn!(error = %e, "spend ledger could not be read");
            let mut resp = error_because(
                StatusCode::PAYMENT_REQUIRED,
                "payment_required",
                "unauditable",
                "the spend ledger could not be read, so this key's ceilings cannot be checked",
            );
            stamp(&mut resp, DENY_HEADER, "unauditable");
            return Err(Box::new(resp));
        }
    };
    let (kept, refused) = filter_candidates_by_budget(
        &state.policy,
        key_id,
        asked,
        candidates,
        &breakdown,
        window.is_some(),
    );
    if kept.is_empty() && !refused.is_empty() {
        let mut resp = error_because(
            StatusCode::PAYMENT_REQUIRED,
            "payment_required",
            "model_token_cap",
            &target_cap_message(&refused),
        );
        stamp(&mut resp, DENY_HEADER, "model_token_cap");
        return Err(Box::new(resp));
    }
    Ok(kept)
}

/// Whether one target is within its own budget, given the ledger's split.
///
/// The one decision the chain filter and the fusion/pipeline filter both need,
/// so it is a named function rather than the same test written twice.
fn target_within_budget(
    policy: &crate::policy::Policy,
    key_id: &str,
    asked: &str,
    provider: &str,
    model: &str,
    breakdown: &ar_tokens::SpendBreakdown,
    windowed: bool,
) -> bool {
    let name = format!("{provider}/{model}");
    let Some(cap) = policy.target_cap(key_id, asked, &name) else {
        return true;
    };
    let spend = breakdown.target(provider, model);
    let spent = if windowed {
        spend.windowed.tokens
    } else {
        spend.total.tokens
    };
    spent < cap
}

/// Drops the candidates whose own budget is spent, and names the ones dropped.
///
/// The `fusion` and `pipeline` strategies do not walk a chain — they build
/// their own candidate list from the combo — so the chain filter does not
/// reach them. A panel member over its budget would spend the operator's
/// money for an answer nobody can use, and a pipeline stage over its budget
/// would fail the whole chain. Both are filtered here, on the same
/// `SpendBreakdown` the chain filter reads.
fn filter_candidates_by_budget(
    policy: &crate::policy::Policy,
    key_id: &str,
    asked: &str,
    candidates: &[ar_route::Candidate],
    breakdown: &ar_tokens::SpendBreakdown,
    windowed: bool,
) -> (Vec<ar_route::Candidate>, Vec<RefusedTarget>) {
    let mut kept = Vec::with_capacity(candidates.len());
    let mut refused = Vec::new();
    for candidate in candidates {
        let provider = candidate.provider.as_str();
        let model = candidate.model.as_ref();
        if target_within_budget(policy, key_id, asked, provider, model, breakdown, windowed) {
            kept.push(candidate.clone());
        } else {
            refused.push(RefusedTarget {
                target: format!("{provider}/{model}"),
            });
        }
    }
    (kept, refused)
}

/// Resolves an `auto/*` alias into a scored chain, or `None` for a concrete name.
///
/// The expected entry point is
/// `ar_route::auto::engine::auto_variant_for_model(name) -> Option<AutoVariant>`.
/// That function does not exist in this build, and `ar_route::auto` is a private
/// module — the same resolver is reached through the crate's public factory
/// [`virtual_combo`], which is what `ar_route`'s own `VirtualFactory` calls. When
/// the engine-level spelling lands, this function is the only thing that changes.
fn auto_chain(state: &AppState, model: &str) -> Option<Vec<ChainTarget>> {
    let combo = virtual_combo(model).ok()?;
    let gate = match state.config.default_combo() {
        DefaultChain::Combo(c) => combo_gate(c),
        DefaultChain::Flat => RouteGate::open(),
    };
    let candidates = state.config.candidates(match state.config.default_combo() {
        DefaultChain::Combo(c) => Some(c),
        DefaultChain::Flat => None,
    });
    if candidates.is_empty() {
        return None;
    }

    let pool: Vec<AutoCandidate> = candidates
        .iter()
        .filter(|c| gate.admit(c))
        .map(|c| {
            let a = AutoCandidate::new(c.provider.clone(), c.model.as_ref()).with_rank(c.rank);
            match c.input_usd_per_mtok {
                Some(price) => a.with_price(price),
                None => a,
            }
        })
        .collect();

    // No latency or circuit-history signal exists yet, so the fitness callback
    // reports a neutral 0.5 rather than an invented number.
    // ponytail: constant task fitness; wire real per-provider latency when
    // `ar-obs` records it, and the ranking gains its other axis.
    let plan = simulate_route(&combo, &pool, &AutoSelector::new(), |_| 0.5).ok()?;
    if plan.chain().is_empty() {
        return None;
    }
    tracing::info!(
        variant = %combo.variant.as_str(),
        chain = plan.chain().len(),
        "auto variant resolved"
    );
    Some(plan.chain().to_vec())
}

/// The `auto/*` family's chain over one combo's own targets.
///
/// The same factory the `auto/*` *model* name uses ([`virtual_combo`] and
/// [`simulate_route`]), pointed at this combo's candidates rather than the
/// server's default pool — a combo that names `auto/cheap` means "score
/// *these* targets the cheap way", not "ignore my targets and use the
/// server's pool".
///
/// `None` when the variant is not one this build carries, or the pool is
/// empty: the caller falls back to the ordinary chain, which is the config
/// order — a documented fallback rather than a 500.
fn auto_chain_over(
    state: &AppState,
    combo: &RouteCombo,
    variant: &str,
) -> Option<Vec<ChainTarget>> {
    let auto = virtual_combo(variant).ok()?;
    let gate = combo_gate(combo);
    let candidates = state.config.candidates(Some(combo));
    if candidates.is_empty() {
        return None;
    }
    let pool: Vec<AutoCandidate> = candidates
        .iter()
        .filter(|c| gate.admit(c))
        .map(|c| {
            let a = AutoCandidate::new(c.provider.clone(), c.model.as_ref()).with_rank(c.rank);
            match c.input_usd_per_mtok {
                Some(price) => a.with_price(price),
                None => a,
            }
        })
        .collect();
    // No latency or circuit-history signal exists yet, so the fitness
    // callback reports a neutral 0.5 rather than an invented number.
    // ponytail: constant task fitness; wire real per-provider latency when
    // `ar-obs` records it, and the ranking gains its other axis.
    let plan = simulate_route(&auto, &pool, &AutoSelector::new(), |_| 0.5).ok()?;
    if plan.chain().is_empty() {
        return None;
    }
    tracing::info!(
        variant = %auto.variant.as_str(),
        chain = plan.chain().len(),
        "auto strategy resolved"
    );
    Some(plan.chain().to_vec())
}

/// The 400 body for a model that names nothing, with the ids that do exist.
///
/// One sentence rather than a catalog dump: the ids a client can actually pick
/// from are in that sentence, and a client that wants the whole list has
/// `/v1/models`.
fn unknown_model(model: &str, known: &[&str]) -> String {
    if known.is_empty() {
        return format!("model {model:?} is not routable; no combo is configured");
    }
    format!(
        "model {model:?} is not a configured combo; routable models are: {}",
        known.join(", ")
    )
}

/// A cache hit served without touching a provider.
///
/// A miss and a body that will not build are the same answer to the caller —
/// this is a cache, and a cache that cannot answer is a miss — so nothing here is
/// an error path.
fn cache_hit(
    cache: &Cache,
    key: &CacheKey,
    planned_winner: Option<&ChainTarget>,
    strategy: Strategy,
) -> Option<Response> {
    let lookup = cache.get(key);
    if lookup.state != CacheState::Hit {
        return None;
    }
    let entry = lookup.entry?;
    // Moved out of the entry rather than cloned: this response is about to
    // become the only owner of a cached body, and a `Bytes` clone is a refcount
    // bump on a payload that can be a megabyte.
    let status = entry.status;
    let content_type = entry.content_type;
    let body = entry.body;
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::OK))
        .header(header::CONTENT_TYPE, content_type)
        .header(CACHE_HEADER, CacheState::Hit.as_header())
        .header(USAGE_HEADER, "attempts=0;cache=hit")
        .header(
            DECISION_HEADER,
            // `planned=`, not `provider=`. The body came from whichever target
            // won when the entry was written, and the entry does not record it —
            // it is a fixed-layout binary record on disk, so adding a field would
            // invalidate every cached file. Naming the current plan's winner as
            // if it had served the response would be a false claim on exactly
            // the header an operator reads when a failover surprises them, so the
            // header says which target *this* request would have used instead.
            // The answer itself is still correct to serve: a combo is one logical
            // model to a client, and weighted/DRR strategies choose a different
            // winner per request by design.
            format!(
                "strategy={strategy};outcome=cache;planned={}:{};attempts=0",
                planned_winner.map_or("-", |t| t.provider.as_str()),
                planned_winner.map_or("-", |t| t.model.as_ref()),
            ),
        )
        .body(Body::from(body))
        .ok()
}

/// Turns a terminal outcome into an HTTP response with the `x-ar-*` headers.
///
/// The decision header carries both the strategy that *chose* the provider and
/// the *outcome*, because an operator debugging a fallback needs both: which
/// rule ran, and what it produced. Collapsing them to one field loses exactly
/// the half that explains the other.
fn decorate(
    outcome: AttemptOutcome,
    resilience: Arc<Resilience>,
    stream: bool,
    dialect: Dialect,
    strategy: Strategy,
    stages: Stages,
    chain: &[ChainTarget],
) -> Response {
    let mut decision = format!(
        "strategy={strategy};outcome={};provider={};model={};last_model={};attempts={}",
        outcome_label(&outcome),
        outcome.provider().map_or("-", ProviderId::as_str),
        outcome.serving_model().unwrap_or("-"),
        // AR-4: `model=` means what *served*, so it is `-` on a failure. That
        // is honest but useless for attribution: a trace that cannot name the
        // model cannot say which member of the chain died. The last attempted
        // model travels in the diagnostic already; naming it here costs
        // nothing and keeps the two fields meaning different things.
        outcome
            .diagnostic()
            .map(|d| d.model.as_ref())
            .unwrap_or("-"),
        outcome.attempts()
    );
    // A session id the bound refused is noted, not silently absent: the
    // client sent a header and deserves to know it did not take.
    let session_rejected = stages.session_rejected;
    if session_rejected {
        decision.push_str(";session=rejected");
    }

    let Stages {
        compression,
        cache_state,
        cache_key,
        planned_target,
        cache,
        model,
        cache_control,
        meta,
        failures,
        continuation,
        session_rejected: _,
    } = stages;

    // Every accounting number the response reports, from one [`ResponseMeta`].
    // Cost is priced in `ar-tokens` against the same row the ledger stores, so a
    // client reading the header and an operator reading `ar cost-report` are
    // looking at the same arithmetic rather than two that can drift.
    let mut builder = Response::builder()
        .header(DECISION_HEADER, decision)
        .header(USAGE_HEADER, format!("attempts={}", outcome.attempts()))
        .header(CACHE_HEADER, cache_state.as_header())
        .header(COMPRESSION_ECHO, compression)
        .header(MODEL_HEADER, model.as_ref())
        .header(VERSION_HEADER, SERVER_VERSION)
        .header(TOKENS_IN_HEADER, meta.tokens_in().to_string())
        .header(TOKENS_OUT_HEADER, meta.tokens_out().to_string())
        .header(RESPONSE_COST_HEADER, meta.cost().usd.as_decimal_string())
        .header(SAVINGS_TOKENS_HEADER, meta.savings_tokens().to_string())
        .header(LATENCY_MS_HEADER, meta.latency_ms().to_string())
        .header(FALLBACK_ATTEMPTS_HEADER, outcome.attempts().to_string());

    // Conditional, matching the reference: an outcome with no provider — the
    // router answering before any dispatch — omits the header rather than
    // reporting a placeholder in a field a client may branch on.
    if let Some(provider) = outcome.provider() {
        builder = builder.header(PROVIDER_HEADER, provider.as_str());
    }

    // This names the last attempted target only. `x-ar-decision`'s model
    // continues to mean the model that served; on failover the two differ.
    if let Some(diagnostic) = outcome.diagnostic() {
        builder = builder.header(
            ATTEMPT_DIAGNOSTIC_HEADER,
            attempt_diagnostic_json(diagnostic),
        );
    }

    // Conditional, not a zero: an elapsed time too short to divide by would make
    // every downstream division nonsense, and an absent header reads as unknown.
    if let Some(tps) = meta.tokens_per_second() {
        builder = builder.header(TOKENS_PER_SECOND_HEADER, format!("{tps:.3}"));
    }

    let resp = match outcome {
        AttemptOutcome::Succeeded {
            upstream,
            provider,
            model,
            ..
        } => {
            // Pass upstream framing through untouched. A `stream: true` request
            // gets `text/event-stream`; a non-stream completion is one JSON
            // chunk and gets `application/json`.
            let ct = if stream {
                "text/event-stream"
            } else {
                "application/json"
            };
            let status = upstream.status;
            // A keepalive only makes sense on a body the client is reading
            // incrementally. A non-stream completion arrives as one JSON chunk,
            // and a comment line injected into it would corrupt the JSON.
            let keepalive = stream.then(|| Keepalive::new(dialect, KEEPALIVE_INTERVAL));
            let served = format!("{}/{}", provider.as_str(), model);
            let store_key =
                cache_key.filter(|_| storable_reply(planned_target.as_deref(), &served));
            match (store_key, cache) {
                // Only a non-streaming completion reaches here with a key; the
                // caller already turned a stream into `CacheState::Bypass`.
                (Some(key), Some(cache)) => builder
                    .header(header::CONTENT_TYPE, ct)
                    .status(status)
                    .body(Body::from_stream(tee_and_store(
                        upstream.stream,
                        cache,
                        key,
                        status.as_u16(),
                        cache_control.no_store,
                        cache_control.ttl,
                    ))),
                _ => {
                    let cut = upstream.cut;
                    // R5: the breaker verdict is settled when this body ends, cut
                    // or clean, so the stream is wrapped before either relay reads it.
                    let (chunks, end_cut) = if stream {
                        let settled = settle_stream(
                            upstream.stream,
                            resilience,
                            provider.as_str(),
                            cut.clone(),
                        );
                        // C2: a cut after the headers is a failed request. The response is
                        // already 200, so the failure log is the only record it leaves.
                        let record = CutRecord {
                            sink: failures,
                            provider: provider.as_str().to_owned(),
                            model: model.to_string(),
                            cut: cut.clone(),
                        };
                        let kept = guarded(settled, record);
                        match continuation {
                            Some(plan) => resumed(kept, cut, plan),
                            None => (kept, cut),
                        }
                    } else {
                        (upstream.stream, cut)
                    };
                    let body = match keepalive.filter(|k| !k.is_noop()) {
                        Some(k) => Body::from_stream(
                            k.relay(chunks, provider.as_str(), model.as_ref())
                                .map(|r| r.map_err(|never| -> std::io::Error { match never {} })),
                        ),
                        None => Body::from_stream(abort_on_cut(chunks, end_cut)),
                    };
                    builder
                        .header(header::CONTENT_TYPE, ct)
                        .status(status)
                        .body(body)
                }
            }
        }
        AttemptOutcome::Retry { after, quota, .. } => {
            // Honour the window we just advertised, in whole seconds. A
            // sub-second window rounds up to 1s rather than to 0.
            let secs = after.as_secs().max(1);
            // AR-2: a spent allowance is a payment problem, not a rate-limit
            // problem. Reporting it as a 429 invites a client back for hours
            // against a provider nobody can use until it is topped up.
            let status = if quota {
                StatusCode::PAYMENT_REQUIRED
            } else {
                StatusCode::TOO_MANY_REQUESTS
            };
            let mut builder = builder.header(header::CONTENT_TYPE, "application/json");
            // A `Retry-After` is a *promise* that retrying then will help, and
            // for a spent allowance it does not: topping up a balance is not
            // something the passage of time performs. Advertising a ~20h
            // midnight window alongside a body that says "no retry within the
            // advertised window can help" tells the client two opposite
            // things, and the header is the one a client library acts on.
            //
            // So a quota exhaustion carries `RateLimit-Reset` — the time the
            // window *does* clear, which is honest — and no `Retry-After`,
            // because there is no retry interval to honour. A throttle keeps
            // both: its window genuinely does re-admit a probe.
            //
            // Built on the outer `builder`, which is what carried the
            // `x-ar-*` headers: starting a fresh `Builder` here would strip
            // every one of them off a 402, and the decision header is exactly
            // what an operator reads to learn the chain refused.
            if !quota {
                builder = builder.header(header::RETRY_AFTER, secs.to_string());
            }
            builder = builder.header(
                ERROR_CLASS_HEADER,
                if quota {
                    "quota_exhausted"
                } else {
                    "throttled"
                },
            );
            // Per-target cooldown rows: `Retry-After` advertises the soonest
            // window, but an agent deciding *which* leg to wait on — or
            // whether to fail over client-side — needs each chain member's own
            // remaining time. The data is the same read `/v1/status` serves;
            // here it rides the response that provoked the question. Quota
            // arms stay bare: a spent allowance has no retry interval to
            // report per target.
            let cooldowns: Vec<serde_json::Value> = if quota {
                Vec::new()
            } else {
                chain
                    .iter()
                    .filter_map(|t| {
                        let remaining = resilience
                            .model_cooling(t.provider.as_str(), t.model.as_ref())
                            .or_else(|| resilience.cooling(t.provider.as_str()))
                            .or_else(|| resilience.breaker_remaining(t.provider.as_str()))?;
                        Some(serde_json::json!({
                            "target": format!("{}/{}", t.provider.as_str(), t.model.as_ref()),
                            "retry_after_secs": remaining.as_secs().max(1),
                        }))
                    })
                    .collect()
            };
            let spec = if quota {
                ErrorSpec::of(
                    status,
                    "insufficient_quota",
                    "every provider in the chain has exhausted its quota; \
                         no retry within the advertised window can help",
                )
                .because("chain_quota_exhausted")
                .classified("quota_exhausted")
            } else {
                ErrorSpec::of(
                    status,
                    "rate_limited",
                    "every provider in the chain is throttled",
                )
                .because("chain_throttled")
                .classified("throttled")
            };
            builder
                .header("ratelimit-reset", secs.to_string())
                .extension(FailNote(if quota {
                    "every provider in the chain is out of quota".to_owned()
                } else {
                    "every provider in the chain is throttled".to_owned()
                }))
                .status(status)
                .body(if cooldowns.is_empty() {
                    json_body(spec)
                } else {
                    json_body_with(spec, cooldowns)
                })
        }
        AttemptOutcome::Failover {
            status,
            provider,
            error_body,
            retry_after,
            ..
        } => {
            let upstream_status = status;
            // Upstream rejections (such as 400 context-length or capability limits)
            // must return BAD_REQUEST at the boundary rather than mutating to BAD_GATEWAY.
            // Mutating to 502 causes edge proxies (e.g. Cloudflare) to drop the JSON
            // payload and serve generic HTML error pages that crash client JSON parsers.
            //
            // B2 ruling (2026-12-07): chain exhaustion is a *service-level* failure,
            // not the client's. A last-status 400 — an upstream rejecting the
            // request itself (context length, capability) — still reaches the
            // client as 400, because that is the one status that asks the client
            // to change the request. Every other last-status collapses to 503
            // (or 429 when the last refusal was a throttle): an echoed 422/404/500
            // reads as "your
            // request is bad" to clients and upstream proxies that do not retry
            // 4xx, and OmniRoute's terminal combo statuses are service-level
            // (503/429/504) for the same reason. 503 survives the Cloudflare edge —
            // only origin 502/504 get their bodies replaced
            // (docs/plans/2026-10-30-upstream-rejections-and-502-cloudflare-html.md).
            let status = match upstream_status {
                x if x == StatusCode::BAD_REQUEST.as_u16() => StatusCode::BAD_REQUEST,
                x if x == StatusCode::TOO_MANY_REQUESTS.as_u16() => StatusCode::TOO_MANY_REQUESTS,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            // The last provider's own identifier, when it is one this build
            // passes through. The reference projects upstream codes through
            // an allowlist (`open-sse/utils/error.ts:43-352`, ~310 entries)
            // before they reach the client, and collapses anything unknown
            // onto the status-derived default — the projection below is that
            // behaviour with the six identifiers a client of this build can
            // actually branch on. Grow the list when a real client needs a new
            // one; never by echoing whatever a provider sent.
            let code = if upstream_status == StatusCode::BAD_REQUEST.as_u16() {
                "upstream_request_rejected"
            } else {
                upstream_code(&error_body).unwrap_or("upstream_unavailable")
            };
            let message = if upstream_status == StatusCode::BAD_REQUEST.as_u16() {
                format!("all providers rejected the request; last was {provider}")
            } else {
                format!("all providers failed; last was {provider}")
            };
            if let Some(retry_after) = retry_after {
                // A window the provider stated is information the client can
                // use; keeping it costs the same header the retry arm already
                // stamps. Sub-second rounds up, as there.
                builder = builder.header(
                    header::RETRY_AFTER,
                    retry_after.as_secs().max(1).to_string(),
                );
            }
            builder
                .header(ERROR_CLASS_HEADER, "upstream_error")
                .header(header::CONTENT_TYPE, "application/json")
                .extension(FailNote(format!("{message} ({code})")))
                .status(status)
                .body(json_body(
                    ErrorSpec::of(status, code, &message).classified("upstream_error"),
                ))
        }
        AttemptOutcome::Abort(report) => {
            // A permanently-retired chain is not an abort the client should
            // wait out: `unavailable_permanent` tells harnesses to fail over
            // to a different combo now rather than retry the same corpse.
            let class = if report.permanent {
                "unavailable_permanent"
            } else {
                "aborted"
            };
            builder
                .header(ERROR_CLASS_HEADER, class)
                .header(header::CONTENT_TYPE, "application/json")
                .extension(FailNote(report.reason.to_string()))
                .status(report.status)
                .body(json_body(
                    ErrorSpec::of(report.status, class, &report.reason)
                        .classified(class),
                ))
        }
    };

    resp.unwrap_or_else(|_| {
        // Every header above is built in-process from a bounded set of strings,
        // so an invalid one is a programming error — but the response still has
        // to be a response.
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

/// Relays a completion while keeping a bounded copy for the cache.
///
/// Only the non-streaming arm: a stream is never cached, so there is no key and
/// no tee. The store happens on the generator's final poll, i.e. after the last
/// byte has already reached the client, so a cache write never delays a relay.
/// Relays a raw-dialect stream, and ends it with an error if the upstream was cut.
///
/// A raw dialect has no in-band frame that names a cut, so a partial reply
/// would reach the client as a clean end of stream. An errored body makes the
/// server drop the connection instead, which a client reads as a failed
/// request. Nothing is added to the bytes already sent.
fn abort_on_cut(
    mut stream: ar_route::ChunkStream,
    cut: ar_route::CutFlag,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send {
    async_stream::stream! {
        while let Some(chunk) = stream.next().await {
            yield Ok(chunk);
        }
        if cut.load(std::sync::atomic::Ordering::SeqCst) {
            yield Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "upstream stream was cut before its end",
            ));
        }
    }
}

/// Did this completion stop at the token ceiling?
///
/// Reads the stop marker of each dialect the reply can be in: OpenAI
/// `finish_reason`, Anthropic `stop_reason`, and Gemini `finishReason`. A reply
/// stopped at the ceiling is a partial answer, and storing it would replay a
/// truncated answer as a complete one (`ar_cache` names this as
/// `store_truncated`, which nothing called before).
fn stopped_at_ceiling(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let openai = value["choices"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| matches!(c["finish_reason"].as_str(), Some("length" | "max_tokens")));
    let anthropic = value["stop_reason"].as_str() == Some("max_tokens");
    let gemini = value["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c["finishReason"].as_str() == Some("MAX_TOKENS"));
    openai || anthropic || gemini
}

/// Past [`CACHE_MAX_BODY`] the buffer is dropped rather than grown: a partial
/// answer replayed from cache looks like a complete one, and `ar_cache` has a
/// named `store_truncated` for exactly that decision.
fn tee_and_store(
    mut stream: ar_route::ChunkStream,
    cache: Arc<Cache>,
    key: CacheKey,
    status: u16,
    no_store: bool,
    ttl: Option<Duration>,
) -> impl futures::Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + use<> {
    async_stream::stream! {
        let mut buf: Vec<u8> = Vec::new();
        let mut keep = true;
        while let Some(chunk) = stream.next().await {
            if keep {
                if buf.len() + chunk.len() <= CACHE_MAX_BODY {
                    buf.extend_from_slice(&chunk);
                } else {
                    keep = false;
                    buf = Vec::new();
                }
            }
            yield Ok(chunk);
        }
        // `no-store` is the write-side kill: the lookup already happened, and
        // this tee's whole job was the write. A caller TTL, when present,
        // shortens the entry — the policy ceiling still wins on the store side
        // ([`ar_cache::Cache::store_with_ttl`]).
        if keep && status < 300 && !no_store && !stopped_at_ceiling(&buf) {
            match ttl {
                Some(ttl) => {
                    cache.store_with_ttl(
                        &key,
                        status,
                        "application/json",
                        Bytes::from(buf),
                        ttl,
                    );
                }
                None => {
                    cache.store(&key, status, "application/json", Bytes::from(buf));
                }
            }
        }
    }
}

/// A stream relay that keeps an idle client alive and names a truncated stream.
/// Two jobs, one wrapper, because they are the same observation from two sides: a
/// client is waiting on bytes that are not coming. While it waits, a keepalive
/// resets its watchdog; if the wait ends because the upstream died rather than
/// because bytes arrived, the in-band error frame is what lets the client say so
/// instead of hanging until its own read times out.
///
/// Both are dialect-aware, which is the whole reason this is not a constant
/// string — see [`Dialect::keepalive`] and [`Dialect::stream_error`].
///
/// The stream is *not* rewritten: every upstream byte reaches the client in order
/// and unchanged, and the two frames this adds are additions a client skips
/// rather than substitutions it has to re-parse.
///
/// The state is a `Copy` struct of `'static` slices and one [`Duration`], moved
/// into the relay body by value — so a twenty-minute generation allocates nothing
/// per frame beyond the `Bytes` it relays.
#[derive(Clone, Copy)]
struct Keepalive {
    /// The frame emitted while the upstream is idle.
    ///
    /// `None` for a dialect with no SSE framing (Ollama), which then relays
    /// untouched.
    frame: Option<&'static str>,
    /// The frame naming a truncated stream. `None` for the same dialect as
    /// `frame`, so no dialect can get a keepalive and no truncation signal.
    truncated: Option<&'static str>,
    /// The dialect whose completion marker [`completion_seen`] looks for.
    dialect: Dialect,
    /// How long a wait may be before a keepalive goes out.
    ///
    /// [`KEEPALIVE_INTERVAL`] in production; a test passes its own so the idle
    /// path runs in milliseconds rather than ten seconds.
    interval: Duration,
    /// Whether a terminator was seen in the frame just relayed.
    ///
    /// A field on the relay rather than a local in the `stream!` body so the
    /// invariant — `None` until the first chunk, `Some(false)` meaning truncated —
    /// is stated once beside the fields it is about rather than inside a macro
    /// expansion where a reader has to expand it to see.
    last_terminated: Option<bool>,
}
impl Keepalive {
    fn new(dialect: Dialect, interval: Duration) -> Self {
        Self {
            frame: dialect.keepalive(),
            truncated: dialect.stream_error(),
            dialect,
            interval,
            last_terminated: None,
        }
    }

    /// Whether this relay has anything to add at all.
    ///
    /// Ollama's is the false case: NDJSON has no comment and no event frame, so
    /// the relay is the identity and is not built at all.
    fn is_noop(&self) -> bool {
        self.frame.is_none() && self.truncated.is_none()
    }

    /// Relays `stream`, emitting a keepalive on every idle interval and a
    /// truncation error if the stream ends without a completion marker.
    ///
    /// The completion check reads a window that spans chunk boundaries (docs/22,
    /// B3) and latches: once a marker is seen, no later chunk can retract it, and
    /// nothing is emitted after the stream's own terminator. `provider` and `model`
    /// are the serving target, named in the truncation log so a real cut and a
    /// missing marker can be told apart (docs/22, B6).
    fn relay(
        self,
        mut stream: ar_route::ChunkStream,
        provider: &str,
        model: &str,
    ) -> impl futures::Stream<Item = Result<Bytes, std::convert::Infallible>> + Send + use<> {
        let mut keepalive = self;
        let (provider, model) = (provider.to_owned(), model.to_owned());
        async_stream::stream! {
            if keepalive.is_noop() {
                while let Some(chunk) = stream.next().await {
                    yield Ok(chunk);
                }
                return;
            }
            // The last TERMINATOR_WINDOW bytes relayed, kept only while no marker
            // has been seen: once latched, nothing reads them again.
            let mut tail: Vec<u8> = Vec::new();
            let mut relayed: u64 = 0;
            loop {
                let next = tokio::time::timeout(keepalive.interval, stream.next()).await;
                match next {
                    Ok(Some(chunk)) => {
                        relayed += 1;
                        if keepalive.last_terminated != Some(true) {
                            let mut window = std::mem::take(&mut tail);
                            window.extend_from_slice(&chunk);
                            keepalive.last_terminated =
                                Some(completion_seen(keepalive.dialect, &window));
                            let keep = window.len().saturating_sub(TERMINATOR_WINDOW);
                            tail = window.split_off(keep);
                        }
                        yield Ok(chunk);
                    }
                    // The upstream finished. If no completion marker crossed, the
                    // client is waiting on a frame that will never arrive, so name
                    // that in-band and say so in the log.
                    Ok(None) => {
                        // `!= Some(true)`, not `== Some(false)`: a stream that
                        // ended before its first chunk is `None`, and a client
                        // handed a silent 200 with no body is the same failure.
                        if keepalive.last_terminated != Some(true)
                            && let Some(frame) = keepalive.truncated
                        {
                            tracing::warn!(
                                dialect = ?keepalive.dialect,
                                provider = %provider,
                                model = %model,
                                relayed,
                                "upstream stream ended without a completion marker; named in-band"
                            );
                            yield Ok(Bytes::from_static(frame.as_bytes()));
                        }
                        return;
                    }
                    // Idle for a whole interval with the stream still open.
                    Err(_elapsed) => {
                        if let Some(frame) = keepalive.frame {
                            yield Ok(Bytes::from_static(frame.as_bytes()));
                        }
                    }
                }
            }
        }
    }
}

/// Bytes of relayed stream kept between chunks for the completion check. Sized
/// for the longest marker plus the whitespace an encoder may place around
/// `"finish_reason"`, with room to spare.
const TERMINATOR_WINDOW: usize = 128;

/// Whether `window` holds the completion marker for `dialect` (docs/22, D2).
///
/// OpenAI completes on `data: [DONE]` or on a `finish_reason` string. Anthropic
/// and Responses keep their own terminators. Ollama has none to look for.
fn completion_seen(dialect: Dialect, window: &[u8]) -> bool {
    match dialect {
        Dialect::OpenAi => openai_done_seen(window) || finish_reason_seen(window),
        Dialect::Anthropic => dialect
            .terminator()
            .is_some_and(|t| window.windows(t.len()).any(|w| w == t)),
        // `response.incomplete` is what a Responses stream ends with when its
        // token budget runs out, which closes it as surely as `response.completed`.
        Dialect::Responses => [&b"response.completed"[..], b"response.incomplete"]
            .iter()
            .any(|t| window.windows(t.len()).any(|w| w == *t)),
        // A `GenerateContentResponse` closes on a string-valued `finishReason`
        // — the check `finish_reason_seen` already runs for raw Gemini streams.
        Dialect::Gemini => finish_reason_seen(window),
        Dialect::Ollama => false,
    }
}

/// `data: [DONE]` opening a line.
///
/// Escaped JSON never puts a raw newline inside a string, so a `\n` before the
/// marker separates a real frame from answer text that spells the same bytes.
fn openai_done_seen(window: &[u8]) -> bool {
    const DONE: &[u8] = b"data: [DONE]";
    window
        .windows(DONE.len())
        .enumerate()
        .any(|(i, w)| w == DONE && (i == 0 || window[i - 1] == b'\n'))
}

/// A `finish_reason` key whose value is a JSON string.
///
/// OpenAI spells the key `finish_reason`. A Gemini stream, relayed raw on the
/// streaming path (docs/22, D6), spells it `finishReason`. Intermediate chunks
/// carry `null`, which does not count. Answer text that spells the key arrives
/// escaped (`\"finish_reason\"`), which does not match the unescaped key.
fn finish_reason_seen(window: &[u8]) -> bool {
    [&b"\"finish_reason\""[..], &b"\"finishReason\""[..]]
        .iter()
        .any(|key| key_with_string_value(window, key))
}

/// Whether `key` occurs in `window` followed by `:` and a JSON string.
fn key_with_string_value(window: &[u8], key: &[u8]) -> bool {
    window.windows(key.len()).enumerate().any(|(i, w)| {
        w == key
            && window[i + key.len()..]
                .trim_ascii_start()
                .strip_prefix(b":")
                .is_some_and(|after| after.trim_ascii_start().first() == Some(&b'"'))
    })
}

/// A short outcome word for the decision header. One token, no spaces, so an
/// operator can `grep` it out of an access log.
fn outcome_label(outcome: &AttemptOutcome) -> &'static str {
    match outcome {
        AttemptOutcome::Succeeded { .. } => "ok",
        AttemptOutcome::Retry { .. } => "retry",
        AttemptOutcome::Failover { .. } => "failover",
        AttemptOutcome::Abort(_) => "abort",
    }
}

/// Serializes only bounded attempt provenance into a response header.
fn attempt_diagnostic_json(diagnostic: &AttemptDiagnostic) -> String {
    serde_json::json!({
        "attempt": diagnostic.attempt,
        "provider": diagnostic.provider.as_str(),
        "attempted_model": diagnostic.model.as_ref(),
        "status": diagnostic.status,
        "classifier_rule": diagnostic.rule,
    })
    .to_string()
}

/// OpenAI-shaped error envelope.
///
/// The `message` is always a router-authored string: an upstream body never
/// reaches the client through this path, which is what keeps a provider's
/// account identifiers out of the response (`docs/04-obs`).
///
/// `type` and `reason` are the two identifiers the reference gateway's
/// `buildErrorBody` emits alongside `code` (`open-sse/utils/error.ts:395-403`).
/// They are additions, not a reshape: `code` and `message` are what every client
/// already parses, and the two new fields are omitted when there is nothing
/// honest to put in them. `type` is the coarse class a client switches on
/// (`invalid_request_error`, `not_found`, `authentication_error`,
/// `rate_limit_error`, `server_error`) and `reason` is the fine-grained,
/// machine-readable cause within it — the pair is what lets a client tell "my
/// API key is wrong" from "your server is down" without string-matching a
/// sentence.
/// The OpenAI-shaped envelope, serialised.
///
/// One function for every error in the crate: the shape is a wire contract, and
/// two places building it is two places a client learns to expect something else.
fn json_body(spec: ErrorSpec<'_>) -> Body {
    let payload = ErrorEnvelope {
        error: ErrorBody {
            kind: spec.kind,
            code: spec.code,
            reason: spec.reason,
            message: spec.message,
            path: spec.path,
            class: spec.class,
        },
    };
    Body::from(serde_json::to_vec(&payload).unwrap_or_else(|_| {
        br#"{"error":{"code":"internal","message":"serialization failed"}}"#.to_vec()
    }))
}

/// [`json_body`] plus one structured field merged into `error`.
///
/// Reserved for the response that carries state the fixed envelope has no
/// field for: `chain_throttled`'s per-target `cooldowns` rows, which let a
/// client see *which* legs are cooling and for how much longer instead of
/// only the aggregate `Retry-After`. Every other error stays on
/// [`json_body`]; a second permanent constructor would be two wire shapes.
fn json_body_with(spec: ErrorSpec<'_>, cooldowns: Vec<serde_json::Value>) -> Body {
    let mut value = serde_json::to_value(ErrorEnvelope {
        error: ErrorBody {
            kind: spec.kind,
            code: spec.code,
            reason: spec.reason,
            message: spec.message,
            path: spec.path,
            class: spec.class,
        },
    })
    .unwrap_or_else(|_| {
        serde_json::json!({"error": {"code": "internal", "message": "serialization failed"}})
    });
    if let Some(err) = value.get_mut("error").and_then(serde_json::Value::as_object_mut) {
        err.insert("cooldowns".to_owned(), serde_json::Value::Array(cooldowns));
    }
    Body::from(
        serde_json::to_vec(&value)
            .unwrap_or_else(|_| br#"{"error":{"code":"internal","message":"serialization failed"}}"#.to_vec()),
    )
}

/// The kind (`error.type`) an [`ErrorSpec`] gets for a status.
///
/// A function rather than a parameter because the status is already decided at
/// every call site and passing it twice is how the two drift; deriving it means a
/// new arm cannot claim a class its status does not have. Bounded to the seven
/// the OpenAI and Anthropic specifications name, so a client can switch on it.
const fn kind_for(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 | 415 => "invalid_request_error",
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found",
        409 => "conflict_error",
        422 => "unprocessable_entity_error",
        429 => "rate_limit_error",
        500..=599 => "server_error",
        _ => "api_error",
    }
}

/// One error body, as the fields the envelope carries.
///
/// `Copy` because a spec is built at a call site and passed by value to two
/// functions, and it is four `Option<&str>` — copying costs nothing an owned
/// `String` would not. Every `&str` in it is router-authored: the `message` is
/// always a sentence this crate wrote and the `code`/`reason` are always from a
/// closed set, which is what keeps an upstream body out of a response a client
/// caches.
#[derive(Clone, Copy)]
struct ErrorSpec<'a> {
    /// Coarse class, derived from the status.
    kind: &'static str,
    /// Specific machine-readable code.
    code: &'a str,
    /// Finer-grained cause within `kind`, when there is one to name.
    ///
    /// The pair `code` + `reason` is what lets a client tell "my API key is
    /// wrong" from "your server is down" without string-matching a sentence, and
    /// it is the addition that a client branching on `code` alone cannot make.
    reason: Option<&'a str>,
    /// Human-readable sentence. Always router-authored.
    message: &'a str,
    /// The path the request asked for, present only on the unknown-route 404.
    path: Option<&'a str>,
    /// The `x-ar-error-class` value, mirrored into the body so a client that
    /// only parses the OpenAI error envelope still learns the terminal class.
    /// `None` on errors that never reached chain dispatch — a rejected
    /// request has no chain outcome to classify.
    class: Option<&'a str>,
}

impl<'a> ErrorSpec<'a> {
    /// Builds a spec for a status and code, with no finer reason.
    fn of(status: StatusCode, code: &'a str, message: &'a str) -> Self {
        Self {
            kind: kind_for(status),
            code,
            reason: None,
            message,
            path: None,
            class: None,
        }
    }

    /// Mirrors the `x-ar-error-class` header into `error.class`, for the
    /// terminal chain outcomes [`decorate`] stamps. A client library that
    /// reads only the body — every OpenAI SDK's error path — sees the same
    /// class a header-aware caller does.
    fn classified(mut self, class: &'a str) -> Self {
        self.class = Some(class);
        self
    }

    /// Adds a `reason`, which is the whole point of having one: a client
    /// branching on `code` alone cannot act on "which of the four things that
    /// produce a 400 happened".
    fn because(mut self, reason: &'a str) -> Self {
        self.reason = Some(reason);
        self
    }

    /// Adds the requested path, for the unknown-route 404.
    ///
    /// A field on the envelope rather than in the message alone: a client
    /// branching on `error.path` is a program, and a program should not have to
    /// parse a sentence to learn which of its own URLs was wrong.
    fn at(mut self, path: &'a str) -> Self {
        self.path = Some(path);
        self
    }
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    /// Coarse class. Serialized as `type` because `type` is a Rust keyword.
    #[serde(rename = "type")]
    kind: &'a str,
    code: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    /// The terminal chain class, mirrored from `x-ar-error-class`.
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<&'a str>,
}

/// Builds a bare error response stamped with a null decision.
fn error(status: StatusCode, message: &str) -> Response {
    error_code(status, "request_rejected", message)
}

/// [`error`] with a caller-chosen `code`.
///
/// The envelope is identical either way — only the `code` string differs — so a
/// client parsing `error.code` sees `model_not_found` instead of a generic verdict
/// that would hide which half of the request was wrong.
fn error_code(status: StatusCode, code: &'static str, message: &str) -> Response {
    error_spec(status, ErrorSpec::of(status, code, message))
}

/// [`error_code`] with a `reason` as well, for a client that has to act on which
/// of several causes fired.
pub(crate) fn error_because(
    status: StatusCode,
    code: &'static str,
    reason: &'static str,
    message: &str,
) -> Response {
    error_spec(status, ErrorSpec::of(status, code, message).because(reason))
}

/// An [`ErrorSpec`] as a `Response`, with the status and the null decision header.
///
/// The one place a spec becomes a response, so every error in this module gets
/// the same `x-ar-decision: strategy=none` stamp — including the ones raised from
/// a layer that never resolved a strategy at all, which is precisely the case a
/// client needs to be able to tell apart.
fn error_spec(status: StatusCode, spec: ErrorSpec<'_>) -> Response {
    let mut resp = json_body(spec).into_response();
    *resp.status_mut() = status;
    resp.extensions_mut()
        .insert(FailNote(spec.message.to_owned()));
    resp.headers_mut().insert(
        HeaderName::from_static(DECISION_HEADER),
        HeaderValue::from_static("strategy=none"),
    );
    resp
}

/// The catch-all for a path no route matched.
///
/// A JSON 404 that names the path, so a client parsing every error as JSON gets
/// something to parse and an operator gets the typo in the log *and* in the
/// response. axum's own fallback is an empty body, which is the specific
/// failure the reference gateway's `[...omnirouteCatchAll]` exists to fix
/// (`route.ts:15-31`): an OpenAI-compatible SDK that hits a typo'd path gets a
/// parse failure on the error path and reports *that*, not the 404.
///
/// Takes the whole [`Request`] only because axum's `fallback` signature hands one
/// to a handler. The method is deliberately not consulted: the reference answers
/// 404 identically for every verb, and axum drops the body for `HEAD` on its own.
pub async fn not_found(req: Request) -> Response {
    let path = req.uri().path().to_owned();
    error_spec(
        StatusCode::NOT_FOUND,
        ErrorSpec::of(
            StatusCode::NOT_FOUND,
            "unknown_route",
            "no route matches this path; the routable paths are the four chat dialects, \
             /v1/completions (the legacy alias), /v1/embeddings, /v1/audio/transcriptions, \
             /v1/audio/translations, /v1/images/generations, /v1/ocr, /v1/models, /healthz \
             and /metrics",
        )
        .because("unknown_route")
        .at(&path),
    )
}

/// Stamps `x-ar-guard` onto a response.
///
/// A trait rather than a free function because the chain already reads as
/// `error(...).with_guard(verdict)` at six call sites, and a free function would
/// make every one of them a two-line expression.
trait WithGuard {
    /// The `x-ar-guard` header value, so a client can see what happened without the
    /// response body having to explain it.
    fn with_guard(self, verdict: GuardVerdict) -> Response;
}

impl WithGuard for Response {
    fn with_guard(mut self, verdict: GuardVerdict) -> Response {
        stamp(&mut self, GUARD_HEADER, verdict.as_header());
        self
    }
}

/// Sets a header on an already-built response, ignoring an invalid value.
///
/// Every header this module stamps is a compile-time constant, so the `Err` arm
/// is a programming error rather than a runtime one — and the alternative
/// (propagating it) would make each of the four call sites carry a `Result` for
/// a value that cannot be wrong.
/// The output-token ceiling a request declares for itself, `0` when it names
/// none.
///
/// A projection needs an upper bound on the response, and the only bound a
/// request carries is the one it chose: `max_tokens`, read straight from the
/// canonical body. A request that names no ceiling projects a `0`-token
/// response, which under-counts — and is the honest projection, because a
/// request that declared no ceiling has told the server nothing to project
/// from.
fn declared_output_ceiling(body: &[u8]) -> u32 {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("max_tokens").and_then(serde_json::Value::as_u64))
        .and_then(|t| u32::try_from(t).ok())
        .unwrap_or(0)
}

pub(crate) fn stamp(resp: &mut Response, name: &str, value: &str) {
    if let (Ok(n), Ok(v)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
        resp.headers_mut().insert(n, v);
    }
}

/// Maps a router error onto a response.
///
/// The status comes from `ar_route` rather than being chosen here, so the
/// attempt loop's own classification — throttle, upstream failure, abort — reaches
/// the client as the same class the router reached.
fn route_error(e: RouteError) -> Response {
    error(e.status(), &e.to_string())
}

/// Upstream error codes this build passes through to the client envelope.
///
/// Closed on purpose, and short on the same purpose: the reference does the
/// same thing at ~310 entries (`SAFE_PUBLIC_ERROR_IDENTIFIERS`,
/// `open-sse/utils/error.ts:43-352`) so a client may branch on `code` without
/// a provider inventing a value it was never promised to parse. Anything not
/// on the list collapses to the router's own `upstream_unavailable`, exactly
/// as an unknown identifier collapses to the reference's status-derived
/// default. Grow only when a real client branches on a new one.
const PASSTHROUGH_ERROR_CODES: &[&str] = &[
    "insufficient_quota",
    "rate_limit_exceeded",
    "model_not_found",
    "context_length_exceeded",
    "invalid_api_key",
    "billing_hard_limit_reached",
];

/// The upstream's error code, when it is one this build passes through.
///
/// Extraction order mirrors the reference (`error.ts:867-868`):
/// `error.code` first, then a top-level `code`; a non-JSON body names nothing,
/// which is the collapse case and not an error.
fn upstream_code(body: &[u8]) -> Option<&'static str> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let code = value
        .get("error")
        .and_then(|error| error.get("code"))
        .or_else(|| value.get("code"))
        .and_then(serde_json::Value::as_str)?;
    PASSTHROUGH_ERROR_CODES
        .iter()
        .copied()
        .find(|known| *known == code)
}

/// `GET /healthz` — liveness only.
///
/// Readiness is P1: there is nothing to be un-ready about until a provider chain
/// exists, and a proxy that 503s on boot because a key is missing is a proxy an
/// operator cannot debug. A gate does not apply here either — a health check that
/// needs a credential is a health check nobody can run from a shell.
pub async fn healthz() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "ok\n",
    )
        .into_response()
}

/// `GET /metrics` — Prometheus text exposition. Behind the gate when one is armed:
/// the series name providers, models and traffic, which a public listener must not
/// hand to an anonymous reader. `/healthz` stays open as a liveness probe.
pub async fn metrics(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if let Err(reason) = authorize(&state, &headers, uri.path()) {
        return *reason;
    }
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        state.metrics.render(),
    )
        .into_response()
}

/// `GET /v1/status` — the live resilience tables and combo shapes as JSON.
///
/// The same read the panel's `/ui/api/resilience` serves, exposed on the data
/// plane so an operator — or a lane-health script — can answer "why is the
/// chain throttled" without shelling into the host: which providers are
/// breaker-open, which `provider:model` pairs are locked out, which
/// credentials are cooling, and how much longer each has left. `/metrics`
/// counts what happened; this names what is being skipped *right now*, which
/// is the question a `chain_throttled` response cannot answer on its own.
///
/// Gate-protected like `/metrics`: the rows name providers, models and
/// credentials, which a public listener must not hand to an anonymous reader.
pub async fn status(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if let Err(reason) = authorize(&state, &headers, uri.path()) {
        return *reason;
    }
    let ids: Vec<&str> = state
        .config
        .providers
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    let snapshot = state.resilience.snapshot(&ids);
    let providers: Vec<serde_json::Value> = snapshot
        .iter()
        .map(|p| {
            serde_json::json!({
                "provider": p.provider,
                "breaker": match p.breaker {
                    BreakerState::Closed => "closed",
                    BreakerState::Open => "open",
                    BreakerState::HalfOpen => "half_open",
                },
                "breaker_failures": p.breaker_failures,
                "breaker_threshold": p.breaker_threshold,
                "breaker_reset_secs": p.breaker_reset_secs,
                "retired": p.retired,
                "retired_models": p.retired_models,
                "coolings": p.coolings.iter().map(|c| serde_json::json!({
                    "model": c.model,
                    "remaining_secs": c.remaining.as_secs(),
                    "failures": c.failures,
                })).collect::<Vec<_>>(),
                "locks": p.locks.iter().map(|c| serde_json::json!({
                    "model": c.model,
                    "remaining_secs": c.remaining.as_secs(),
                    "failures": c.failures,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    // The combo table rides along because "is the lane healthy" is a question
    // about chains, not providers: a status answer that named only providers
    // would still leave the operator matching `deep-stack` to `nvidia`
    // themselves. Targets and pool are the dispatch order the router will
    // actually try.
    let combos: Vec<serde_json::Value> = state
        .config
        .combos
        .iter()
        .map(|c| {
            let target = |t: &crate::config::ComboTarget| {
                serde_json::json!({
                    "provider": t.provider.as_str(),
                    "model": t.model,
                })
            };
            // Dispatchability is the question `chain_throttled` cannot answer:
            // a combo whose every leg is *retired* is permanently dead and a
            // client should fail over now, while one whose legs are merely
            // cooling recovers on its own. `is_cooling_for` already folds
            // cooling + retired + pool-locked into one "unusable" verdict;
            // the retired/cooling split below is what separates the two.
            let mut usable = 0usize;
            let mut retired = 0usize;
            let mut cooling = 0usize;
            for t in c.targets.iter().chain(c.pool.iter()) {
                let p = t.provider.as_str();
                let m = t.model.as_ref();
                if state.resilience.is_cooling_for(p, m) {
                    if state.resilience.is_retired_model(p, m)
                        || state.resilience.is_retired_provider(p)
                    {
                        retired += 1;
                    } else {
                        cooling += 1;
                    }
                } else {
                    usable += 1;
                }
            }
            let total = usable + retired + cooling;
            let state_name = if usable == total {
                "ok"
            } else if usable > 0 {
                "degraded"
            } else {
                "down"
            };
            // Permanent means every unusable leg is retired — no timer will
            // bring it back. A down combo with even one cooling leg is still
            // transient.
            let permanent = usable == 0 && cooling == 0 && retired > 0;
            serde_json::json!({
                "id": c.id,
                "strategy": c.strategy.as_str(),
                "targets": c.targets.iter().map(target).collect::<Vec<_>>(),
                "pool": c.pool.iter().map(target).collect::<Vec<_>>(),
                "max_attempts": c.max_attempts,
                "max_ttft_ms": c.max_ttft_ms,
                "legs": {
                    "total": total,
                    "usable": usable,
                    "retired": retired,
                    "cooling": cooling,
                },
                "state": state_name,
                "permanent": permanent,
            })
        })
        .collect();
    let body = serde_json::json!({
        "providers": providers,
        "combos": combos,
        "open_breakers": snapshot.iter().filter(|p| p.breaker != BreakerState::Closed).count(),
        "cooling": snapshot.iter().map(|p| p.coolings.len() + p.locks.len()).sum::<usize>(),
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// One `/v1/models` card, in the OpenAI catalog shape.
///
/// `created` is the registry snapshot's build stamp, not a per-model date: the
/// snapshot is the thing a card describes, and no per-model publication date
/// exists to report. `permission` is empty because nothing here grants a
/// per-model scope — auth is one gate for the whole server, and a card that
/// claimed a narrower scope would be describing a capability this crate does not
/// have. `context_length` is the provider's declared ceiling, and it is always
/// emitted: a discovery client drops a card that omits it, so leaving it out
/// would delete the model from every `/v1/models`-driven picker rather than
/// merely under-report it. `lane` is always emitted for the same reason: a
/// discovery-driven harness filters decision models out of a streaming picker
/// by reading it, and a card that omitted it would be indistinguishable from a
/// chat card and land in the picker.
fn card_json(c: &crate::models::ModelCard) -> serde_json::Value {
    // A zero output ceiling is an absent figure, not a claim: no model emits
    // nothing. Serialised only when known, so a client reading the field can
    // trust that a number there is a real one.
    let mut card = serde_json::json!({
        "id": c.id,
        "object": "model",
        "created": ar_registry::BUILT_AT,
        "owned_by": c.provider,
        "context_length": c.context_length,
        "input_image": c.input_image,
        "permission": Vec::<String>::new(),
        "root": c.id,
        "ar_upstream_model": c.upstream_model,
        "lane": c.lane,
    });
    if c.max_output_tokens > 0 {
        card["max_output_tokens"] = serde_json::json!(c.max_output_tokens);
    }
    // EXEC-04's routing metadata, additive: `lifecycle` only when the
    // lifecycle table tracks the pair (untracked is absent, not `null`).
    // `cost_class` is always emitted — it is the fail-closed verdict, and a
    // card that omitted it would read as "unpriced" to a `$0`-gated picker.
    // `privacy_tier` is emitted only when the card can honestly name one:
    // provider cards always can, while a combo card omits it when its legs
    // are not uniformly free or zero-training rather than advertising
    // `free_open` on a chain that can spend.
    if let Some(lifecycle) = c.lifecycle {
        card["lifecycle"] = serde_json::json!(lifecycle);
    }
    if let Some(privacy_tier) = c.privacy_tier {
        card["privacy_tier"] = serde_json::json!(privacy_tier);
    }
    card["cost_class"] = serde_json::json!(c.cost_class);
    card
}

/// The catalog in the order OmniRoute serves it.
///
/// Port of `sortCatalogModelsProviderGrouped`
/// (`src/app/api/v1/models/catalogOrder.ts:56-77`): the combo block first, then
/// providers in registry precedence, then unknown providers in code-unit order,
/// with input order preserved inside every group.
///
/// The stable sort is `sort_by` plus an input index, not `sort_by_key` alone —
/// Rust's slice sort is already stable, so the index is what carries *which* group
/// each card came from through the comparison. Without it two cards in one group
/// would compare equal and fall back to whichever the unstable comparison
/// happened to leave first.
///
/// A combo card is one whose id equals its `owned_by`, which is how
/// [`crate::config::ServerConfig::model_cards_with`] builds them: a combo's
/// targets are private to the router, so the card is named after the combo
/// itself.
fn catalog_order(cards: &[crate::models::ModelCard]) -> Vec<&crate::models::ModelCard> {
    let annotated: Vec<(i64, &str, usize, &crate::models::ModelCard)> = cards
        .iter()
        .enumerate()
        .map(|(index, c)| {
            let group = group_key(c);
            (
                ar_registry::order::group_sort_priority(group),
                group,
                index,
                c,
            )
        })
        .collect();
    let mut annotated = annotated;
    annotated.sort_by(|a, b| {
        a.0.cmp(&b.0)
            // Both unknown: the code-unit tiebreak upstream applies to two
            // `Infinity` priorities. `&str`'s `Ord` is byte order, which is the
            // same thing for the ASCII ids a provider prefix is.
            .then_with(|| {
                if a.0 == i64::MAX {
                    a.1.cmp(b.1)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| a.2.cmp(&b.2))
    });
    annotated.into_iter().map(|(_, _, _, c)| c).collect()
}

/// The group one card sorts in: the combo bucket, else its `owned_by`.
///
/// Port of `modelGroupKey` (`catalogOrder.ts:42-50`). The id-prefix fallback is
/// kept for a card whose `provider` is empty — upstream calls that path
/// defensive, and a card built here always has one.
fn group_key(c: &crate::models::ModelCard) -> &str {
    if c.id == c.provider {
        return ar_registry::order::COMBO_GROUP;
    }
    if c.provider.is_empty() {
        return c.id.split_once('/').map_or(c.id.as_str(), |(p, _)| p);
    }
    &c.provider
}

/// Reads the catalog, counting a revalidation when this read triggered one.
///
/// Both catalog routes go through it so `ar_models_refresh_total` follows the
/// refresh work actually done rather than one route's traffic — a counter that
/// tracked reads could not tell a revalidating catalog from an idle one.
fn cached_models(state: &AppState) -> crate::models::Cached {
    let cached = state.models.get();
    // Count revalidations, not reads: a counter that tracks traffic cannot tell a
    // revalidating catalog from an idle one.
    if cached.revalidated {
        state.metrics.observe_models_refresh();
    }
    cached
}

/// `GET /v1/models` — OpenAI-compatible catalog, stale-while-revalidate 60s.
pub async fn models(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if let Err(reason) = authorize(&state, &headers, uri.path()) {
        return *reason;
    }
    let cached = cached_models(&state);
    let payload = serde_json::json!({
        "object": "list",
        "data": catalog_order(&cached.cards).into_iter().map(card_json).collect::<Vec<_>>(),
    });
    let age = state.models.age().map_or(0, |a| a.as_secs());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        // `stale` is how an operator sees that a revalidation is pending without
        // reading the body.
        .header(CACHE_HEADER, if cached.stale { "stale" } else { "fresh" })
        .header("x-ar-models-age-seconds", age.to_string())
        .body(Body::from(serde_json::to_vec(&payload).unwrap_or_else(
            |_| br#"{"object":"list","data":[]}"#.to_vec(),
        )))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `HEAD /v1/models` — availability probe, headers only, no body.
///
/// RFC 9110 §9.3.2. Registered explicitly because axum does not derive it: a
/// `.get()` route answers an unregistered method with 405, so without this an
/// SDK that probes the catalog with HEAD reads a refusal. It stays separate from
/// [`models`] rather than sharing it so the probe never enumerates the catalog —
/// a `HEAD` that built a card body to throw it away would be work per probe on
/// the one route an SDK hits hardest.
pub async fn models_head(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if let Err(reason) = authorize(&state, &headers, uri.path()) {
        return *reason;
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::empty())
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `GET /v1/models/{model}` — one card, or a 404 naming the miss.
///
/// The whole reason this route exists: without it a single-model lookup falls
/// through to the JSON 404, which names a *path* and not a *model*, and a client
/// validating a model id cannot tell a typo from a missing route.
///
/// The lookup is exact-first, then case-insensitive, because a client that
/// normalises a mixed-case catalog id to lowercase should still resolve the real
/// card rather than report a miss. It resolves against the *configured* catalog,
/// so a miss here means this server does not serve that model — not that the
/// registry lacks it.
pub async fn model(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(model): Path<String>,
) -> Response {
    if let Err(reason) = authorize(&state, &headers, uri.path()) {
        return *reason;
    }
    let cached = cached_models(&state);
    let found = cached.cards.iter().find(|c| c.id == model).or_else(|| {
        cached
            .cards
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(&model))
    });

    match found {
        Some(card) => json_response(&card_json(card), cached.stale),
        None => error_because(
            StatusCode::NOT_FOUND,
            "model_not_found",
            "not_in_catalog",
            &format!("model {model:?} is not in the catalog"),
        ),
    }
}

/// A JSON body with the catalog's freshness verdict, 200 unless told otherwise.
///
/// The `x-ar-cache` header here is *catalog* freshness, not the response cache's
/// hit/miss: this is the one route with two caches, and the response cache's
/// verdict on a catalog read would mean nothing to a client.
fn json_response(payload: &serde_json::Value, stale: bool) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(CACHE_HEADER, if stale { "stale" } else { "fresh" })
        .body(Body::from(
            serde_json::to_vec(payload).unwrap_or_else(|_| b"null".to_vec()),
        ))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use super::{ATTEMPT_DIAGNOSTIC_HEADER, DECISION_HEADER};
    use super::{
        CACHE_HEADER, COMPRESSION_ECHO, CacheControl, CutRecord, DENY_HEADER, Dialect,
        FALLBACK_ATTEMPTS_HEADER, FailNote, FailureSink, Keepalive, LATENCY_MS_HEADER,
        MODEL_HEADER, PROVIDER_HEADER, RESPONSE_COST_HEADER, SAVINGS_TOKENS_HEADER,
        ServingAttribution, Stages, TOKENS_IN_HEADER, TOKENS_OUT_HEADER, TOKENS_PER_SECOND_HEADER,
        USAGE_FRAME_CAP, UsageScanner, UsageTee, VERSION_HEADER, accept_forces_stream, build_chain,
        card_json, completion_seen, declares_stream, decorate, epoch_now, error, error_because,
        kind_for, model, models_head, not_found, note_failure, outcome_label, require_json,
        resolve, status, unknown_model,
    };
    use super::{
        Continuation, ContinuationAccounting, ContinuationTarget, DeferredRelay, SentText,
        StreamTail, chunk_is_done_only, chunk_is_error_only, deferred_relay, request_uses_tools,
        resume_body, resumed,
    };
    use crate::app::{AppState, Components};
    use crate::config::{ComboTarget, ServerConfig};
    use crate::models::ModelCard;
    use ar_route::{
        AbortReport, ArExec, AttemptDiagnostic, AttemptOutcome, CanonicalRequest, ExecError,
        MediaReply, ProviderId, Strategy, Strng, Upstream,
    };
    use ar_route::{ChunkStream, CutFlag};
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use axum::response::Response;
    use bytes::Bytes;
    use futures::StreamExt;

    fn candidate(provider: &str) -> ar_route::Candidate {
        ar_route::Candidate::new(ProviderId::new(provider), "m")
    }

    /// A server whose catalog is exactly `extra`, and which the routes that need
    /// a `State` can be driven against.
    fn state(extra: Vec<ModelCard>) -> AppState {
        Components {
            extra_models: extra,
            ..Components::unconfigured(ServerConfig::single(0, Strategy::Priority, Vec::new()))
        }
        .into_state()
    }

    /// A server with one dispatchable provider, for the request-path tests.
    ///
    /// The executor is `NullExec`, so a request that survives to dispatch fails
    /// there — which is the useful signal here: it distinguishes "refused at the
    /// edge" from "reached the pipeline", which is exactly what the 415 and Accept
    /// tests are about.
    fn routed() -> AppState {
        let components = Components::unconfigured(one_provider_config());
        let exec = components.exec.clone();
        Components { exec, ..components }.into_state()
    }

    /// The same one-provider server with the executor swapped, for the tests
    /// that must observe what dispatch forwards rather than only that it
    /// refused. `NullExec` records nothing, which is exactly what these tests
    /// cannot work with.
    fn routed_under(exec: Arc<dyn ArExec>) -> AppState {
        Components {
            exec,
            ..Components::unconfigured(one_provider_config())
        }
        .into_state()
    }

    /// [`routed_under`], plus the in-memory usage ledger an accounting test
    /// needs to observe the write rather than only the headers.
    fn routed_with_ledger(
        exec: Arc<dyn ArExec>,
        ledger: Arc<Mutex<ar_tokens::Ledger>>,
    ) -> AppState {
        Components {
            exec,
            ledger: Some(ledger),
            ..Components::unconfigured(one_provider_config())
        }
        .into_state()
    }

    /// Answers every chat dispatch with the canned chunks as a stream.
    struct CannedExec(Vec<&'static str>);

    impl ArExec for CannedExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let chunks: Vec<Bytes> = self.0.iter().map(|c| Bytes::from(*c)).collect();
            Box::pin(async move { Ok(Upstream::success(Box::pin(futures::stream::iter(chunks)))) })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    /// The config every request-path test dispatches against: provider `p`
    /// serving model `m` on a loopback URL no test ever dials.
    fn one_provider_config() -> ServerConfig {
        let mut config = ServerConfig::single(
            0,
            Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("p"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "m",
            Strategy::Priority,
            vec![ComboTarget::new(ProviderId::new("p"), "m")],
        )];
        config
    }

    /// A two-provider server whose combo routes with `lkgp`, so the pin
    /// table is what decides the chain.
    fn lkgp_state() -> AppState {
        let mut config = ServerConfig::single(
            0,
            Strategy::Lkgp,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("first"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("second"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "combo",
            Strategy::Lkgp,
            vec![
                ComboTarget::new(ProviderId::new("first"), "m"),
                ComboTarget::new(ProviderId::new("second"), "m"),
            ],
        )];
        Components::unconfigured(config).into_state()
    }

    /// A config whose combo is a `fusion` panel over two providers, with an
    /// optional named judge — the shape the judge half exists for.
    fn fusion_config(judge: Option<&str>) -> ServerConfig {
        let mut config = ServerConfig::single(
            0,
            Strategy::Fusion,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("a"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("b"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        let mut combo = crate::config::RouteCombo::new(
            "m",
            Strategy::Fusion,
            vec![
                ComboTarget::new(ProviderId::new("a"), "m"),
                ComboTarget::new(ProviderId::new("b"), "m"),
            ],
        );
        combo.judge_model = judge.map(str::to_owned);
        config.combos = vec![combo];
        config
    }

    /// A two-stage pipeline server, and an executor that answers each stage
    /// with its own provider's name.
    fn pipeline_config() -> ServerConfig {
        let mut config = ServerConfig::single(
            0,
            Strategy::Pipeline,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("a"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("b"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "m",
            Strategy::Pipeline,
            vec![
                ComboTarget::new(ProviderId::new("a"), "m"),
                ComboTarget::new(ProviderId::new("b"), "m"),
            ],
        )];
        config
    }

    /// Answers each stage with a body naming the provider that served it, and
    /// records the bodies it was handed so a test can see what the *next*
    /// stage received.
    ///
    /// The list is shared with the test rather than owned by the executor: the
    /// executor lives inside the server's state, and the test needs to read
    /// what it saw.
    struct StagedExec {
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl StagedExec {
        fn new() -> (Arc<Self>, StagedSeen) {
            let seen: StagedSeen = Arc::new(Mutex::new(Vec::new()));
            (Arc::new(Self { seen: seen.clone() }), seen)
        }
    }

    /// The stages a test can read: the provider, and the body it was handed.
    type StagedSeen = Arc<Mutex<Vec<(String, String)>>>;

    impl ArExec for StagedExec {
        fn post_chat<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let body = String::from_utf8_lossy(&canonical.body).into_owned();
            let name = provider.as_str().to_owned();
            if let Ok(mut seen) = self.seen.lock() {
                seen.push((name.clone(), body));
            }
            let answer = format!(r#"{{"choices":[{{"message":{{"content":"from {name}"}}}}]}}"#);
            Box::pin(async move {
                Ok(Upstream::success(Box::pin(futures::stream::once(
                    async move { bytes::Bytes::from(answer) },
                ))))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(
                async move { Err(ExecError::Transport("no media in this fixture".to_owned())) },
            )
        }
    }

    /// The regression that pins `pipeline` as a **staged** dispatch.
    ///
    /// It used to be wired to nothing: the server had no `Strategy::Pipeline`
    /// branch, so a `strategy: pipeline` combo went through the ordinary
    /// attempt loop, where the stages became *fallbacks* — the second stage
    /// answered the client's question instead of the first stage's. A combo
    /// that said `pipeline` silently did something else.
    ///
    /// The proof is the second stage's input: it must carry the **first
    /// stage's answer**, not the client's question.
    #[tokio::test]
    async fn a_pipeline_stage_feeds_the_next_stage() {
        let (exec, _seen) = StagedExec::new();
        let router = crate::app::app(
            Components {
                exec: exec.clone(),
                ..Components::unconfigured(pipeline_config())
            }
            .into_state(),
        );
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"the question"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_of(resp).await;
        assert_eq!(
            body["choices"][0]["message"]["content"], "from b",
            "the LAST stage's answer is the client's answer"
        );

        let seen = exec.seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert_eq!(seen.len(), 2, "both stages ran: {seen:?}");
        assert_eq!(seen[0].0, "a", "the first stage is the first target");
        assert_eq!(seen[1].0, "b", "the second stage is the second target");
        assert!(
            seen[1].1.contains("from a"),
            "the second stage must receive the first stage's answer: {:?}",
            seen[1].1
        );
        assert!(
            !seen[1].1.contains("the question"),
            "the second stage must NOT receive the client's question again: {:?}",
            seen[1].1
        );
    }

    fn routed_fusion(exec: Arc<dyn ArExec>, judge: Option<&str>) -> AppState {
        Components {
            exec,
            ..Components::unconfigured(fusion_config(judge))
        }
        .into_state()
    }

    /// Refuses every dispatch with the canned upstream verdict — the
    /// projection tests' provider-surfaces-errors fixture.
    struct FailingExec(u16, &'static str);

    impl ArExec for FailingExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let status = self.0;
            let body = self.1;
            Box::pin(async move {
                Ok(Upstream::failure(
                    StatusCode::from_u16(status).expect("a status the fixture picked"),
                    Bytes::from_static(body.as_bytes()),
                    None,
                ))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    /// Records the canonical body of every dispatch, then answers with an
    /// empty 200 stream — the smallest upstream an observable dispatch test
    /// can drive.
    struct RecordingExec(Arc<Mutex<Vec<Bytes>>>);

    impl ArExec for RecordingExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            self.0
                .lock()
                .expect("recorder lock")
                .push(canonical.body.clone());
            Box::pin(async move {
                // One inert OpenAI chunk, not an empty stream: since the MW5
                // first-byte gate, a 2xx whose stream yields no byte fails
                // over, and an empty fixture stream would turn every streamed
                // test into a 503.
                Ok(Upstream::success(Box::pin(futures::stream::once(async {
                    Bytes::from_static(b"data: {\"choices\":[{\"delta\":{}}]}\n\n")
                }))))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            // The chat recorder is only pointed at chat paths; a media dispatch
            // reaching it means a test wired the wrong route.
            Box::pin(async move {
                Err(ExecError::Transport(
                    "the recording exec serves no media path".to_owned(),
                ))
            })
        }
    }

    /// Drives one request through the real router, every layer included.
    async fn drive(app: &axum::Router, req: axum::http::Request<axum::body::Body>) -> Response {
        use tower::ServiceExt;
        app.clone().oneshot(req).await.expect("router answers")
    }

    /// A chat POST with a JSON body, plus any extra headers.
    fn chat(body: &str, extra: &[(&str, &str)]) -> axum::http::Request<axum::body::Body> {
        let mut req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("POST")
            .uri("/v1/chat/completions")
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_owned()))
            .expect("request builds");
        for (name, value) in extra {
            req.headers_mut().insert(
                axum::http::HeaderName::try_from(*name).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        req
    }

    #[test]
    fn names_the_ids_that_do_exist_in_an_unknown_model_error() {
        let got = unknown_model("gpt-4o", &["default", "cheap"]);
        assert!(got.contains("gpt-4o"), "unhelpful error: {got}");
        assert!(got.contains("default, cheap"), "unhelpful error: {got}");
    }

    #[test]
    fn says_so_plainly_when_no_combo_is_configured() {
        assert!(unknown_model("m", &[]).contains("no combo is configured"));
    }

    #[test]
    fn puts_the_picked_provider_first() {
        let cands = [candidate("a"), candidate("b")];
        let chain = build_chain(&ProviderId::new("b"), &cands);
        assert_eq!(chain[0].provider.as_str(), "b");
    }

    #[test]
    fn deduplicates_a_provider_appearing_on_two_models() {
        let cands = [candidate("a"), candidate("a"), candidate("b")];
        let chain = build_chain(&ProviderId::new("a"), &cands);
        assert_eq!(
            chain.len(),
            2,
            "a repeated provider must not be attempted twice: {chain:?}"
        );
    }

    #[test]
    fn keeps_both_models_of_one_multi_credential_provider() {
        // The failure domain is the credential, not the provider: a combo
        // pairing two models on one multi-key provider must keep both
        // targets, or its fallback chain is the winner alone and a single
        // 429 ends the request with nothing left to fail over to.
        let cands = [
            ar_route::Candidate::new(ProviderId::new("nvidia"), "glm-5.3"),
            ar_route::Candidate::new(ProviderId::new("nvidia"), "kimi-k3"),
        ];
        let chain = build_chain(&ProviderId::new("nvidia"), &cands);
        assert_eq!(
            chain.len(),
            2,
            "a same-provider fallback that dedupes away is no fallback: {chain:?}"
        );
    }

    /// The regression that pins the session reaching the strategy.
    ///
    /// The `lkgp` strategy reads the pin the server wrote for the session's
    /// last good provider. The server *wrote* that pin on every success, and
    /// the strategy's own unit tests passed, because the unit tests call
    /// `pick` directly with a session. The request path did not: it called
    /// `pick(strategy, None, …)`, so the pin was never read and `lkgp` behaved
    /// exactly like `priority` on every live request.
    ///
    /// This test drives the *server's* chain builder, so it fails on the old
    /// code (the chain leads with the config order) and passes on the fixed
    /// code (the chain leads with the pinned provider).
    #[test]
    fn the_lkgp_pin_reaches_the_live_routing_path() {
        let state = lkgp_state();
        // The pin names the *second* provider, so a config-order chain and a
        // pin-honouring chain differ.
        state.lkgp.record("sess-1", &ProviderId::new("second"));
        let plan = resolve(
            &state,
            &CanonicalRequest {
                model: Strng::from("combo"),
                body: Bytes::new(),
                stream: false,
                session: Some(Strng::from("sess-1")),
                tool_namespaces: ar_translate::ToolNamespaces::default(),
                deadline: None,
            },
        )
        .expect("the combo resolves");
        assert_eq!(
            plan.chain.first().map(|t| t.provider.as_str()),
            Some("second"),
            "the pinned provider must lead the chain: {:?}",
            plan.chain
        );
    }

    /// The same path, with no session: a client that sent no stickiness key
    /// must get the config order, not somebody else's pin.
    #[test]
    fn a_request_without_a_session_ignores_the_pin() {
        let state = lkgp_state();
        state.lkgp.record("sess-1", &ProviderId::new("second"));
        let plan = resolve(
            &state,
            &CanonicalRequest {
                model: Strng::from("combo"),
                body: Bytes::new(),
                stream: false,
                session: None,
                tool_namespaces: ar_translate::ToolNamespaces::default(),
                deadline: None,
            },
        )
        .expect("the combo resolves");
        assert_eq!(
            plan.chain.first().map(|t| t.provider.as_str()),
            Some("first"),
            "an anonymous request must not inherit a session's pin: {:?}",
            plan.chain
        );
    }

    /// A combo's `max_ttft_ms` reaches the plan the request path reads, so the
    /// first-byte override applies to this combo's attempts and no other's.
    #[test]
    fn a_combos_max_ttft_ms_reaches_the_plan() {
        let mut config = one_provider_config();
        config.combos[0].max_ttft_ms = Some(2500);
        let state = Components::unconfigured(config).into_state();
        let plan = resolve(
            &state,
            &CanonicalRequest {
                model: Strng::from("m"),
                body: Bytes::new(),
                stream: true,
                session: None,
                tool_namespaces: ar_translate::ToolNamespaces::default(),
                deadline: None,
            },
        )
        .expect("the combo resolves");
        assert_eq!(plan.max_ttft_ms, Some(2500));
    }

    #[test]
    fn labels_a_succeeded_outcome_ok() {
        assert_eq!(
            outcome_label(&AttemptOutcome::Succeeded {
                provider: ProviderId::new("p"),
                model: Strng::from("m"),
                attempts: 1,
                diagnostic: None,
                upstream: Upstream::success(Box::pin(futures::stream::empty())),
            }),
            "ok"
        );
    }

    #[test]
    fn labels_an_abort_as_abort() {
        let report = AbortReport {
            status: axum::http::StatusCode::BAD_REQUEST,
            reason: "bad".to_owned(),
            tried: 1,
            last_provider: None,
            diagnostic: None,
            permanent: false,
        };
        assert_eq!(outcome_label(&AttemptOutcome::Abort(report)), "abort");
    }

    // --- response-header emission ----------------------------------------

    fn succeeded(attempts: u16) -> AttemptOutcome {
        AttemptOutcome::Succeeded {
            provider: ProviderId::new("openai"),
            model: Strng::from("gpt-5.4"),
            attempts,
            diagnostic: None,
            upstream: Upstream::success(Box::pin(futures::stream::empty())),
        }
    }

    fn headers_for(meta: ar_tokens::ResponseMeta, attempts: u16) -> HeaderMap {
        let resp = decorate(
            succeeded(attempts),
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            Stages {
                failures: FailureSink::none(),
                continuation: None,
                compression: "default;engines=-".to_owned(),
                cache_state: ar_cache::CacheState::Miss,
                cache_key: None,
                planned_target: None,
                cache: None,
                model: ar_route::Strng::from("m"),
                cache_control: CacheControl::default(),
                meta,
                session_rejected: false,
            },
            &[],
        );
        resp.headers().clone()
    }

    fn header_of(map: &HeaderMap, name: &str) -> String {
        map.get(name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .to_str()
            .expect("header text")
            .to_owned()
    }

    #[test]
    fn stamps_the_token_pair_the_response_meta_carries() {
        let meta = ar_tokens::ResponseMeta::from_upstream(
            &ar_tokens::PricingTable::default(),
            "openai",
            "gpt-4o",
            &serde_json::json!({ "prompt_tokens": 120, "completion_tokens": 34 }),
        )
        .with_latency(Duration::from_secs(2));
        let headers = headers_for(meta, 1);
        assert_eq!(
            (
                header_of(&headers, TOKENS_IN_HEADER).as_str(),
                header_of(&headers, TOKENS_OUT_HEADER).as_str()
            ),
            ("120", "34")
        );
    }

    #[test]
    fn stamps_the_cost_at_the_ledger_precision() {
        // Six decimals, because the ledger stores integer micro-dollars and a
        // header at another width would read as a different amount.
        let headers = headers_for(ar_tokens::ResponseMeta::default(), 1);
        assert_eq!(header_of(&headers, RESPONSE_COST_HEADER), "0.000000");
    }

    #[test]
    fn stamps_the_savings_a_compression_stage_reported() {
        let headers = headers_for(
            ar_tokens::ResponseMeta::default().with_savings_tokens(128),
            1,
        );
        assert_eq!(header_of(&headers, SAVINGS_TOKENS_HEADER), "128");
    }

    #[test]
    fn stamps_the_latency_in_whole_milliseconds() {
        let headers = headers_for(
            ar_tokens::ResponseMeta::default().with_latency(Duration::from_millis(42)),
            1,
        );
        assert_eq!(header_of(&headers, LATENCY_MS_HEADER), "42");
    }

    #[test]
    fn stamps_the_fallback_attempts_the_attempt_loop_spent() {
        let headers = headers_for(ar_tokens::ResponseMeta::default(), 3);
        assert_eq!(header_of(&headers, FALLBACK_ATTEMPTS_HEADER), "3");
    }

    #[test]
    fn names_the_serving_model_when_a_dispatcher_resolved_one() {
        // The combo the client spelled cannot identify which member answered:
        // a combo holding three models on one provider dispatches each of them
        // in turn, and only the target's own name separates the rows. The
        // fixture's `succeeded` carries `gpt-5.4` for exactly the case where
        // the client asked for something else.
        let headers = headers_for(ar_tokens::ResponseMeta::default(), 1);
        assert!(
            header_of(&headers, DECISION_HEADER).contains("model=gpt-5.4"),
            "the decision header names the target the loop resolved, not the request's spelling"
        );
    }

    #[test]
    fn distinguishes_a_serving_fallback_from_the_rejected_attempt() {
        let mut outcome = succeeded(2);
        if let AttemptOutcome::Succeeded { diagnostic, .. } = &mut outcome {
            *diagnostic = Some(AttemptDiagnostic {
                provider: ProviderId::new("nvidia"),
                model: Strng::from("minimaxai/minimax-m3.1-flash"),
                attempt: 1,
                status: 400,
                rule: "unclassified_400",
            });
        }
        let resp = decorate(
            outcome,
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            Stages {
                failures: FailureSink::none(),
                continuation: None,
                compression: "default;engines=-".to_owned(),
                cache_state: ar_cache::CacheState::Miss,
                cache_key: None,
                planned_target: None,
                cache: None,
                model: Strng::from("deep-stack"),
                cache_control: CacheControl::default(),
                meta: ar_tokens::ResponseMeta::default(),
                session_rejected: false,
            },
            &[],
        );
        assert!(header_of(resp.headers(), DECISION_HEADER).contains("model=gpt-5.4"));
        let diagnostic: serde_json::Value =
            serde_json::from_str(&header_of(resp.headers(), ATTEMPT_DIAGNOSTIC_HEADER))
                .expect("diagnostic is JSON");
        assert_eq!(diagnostic["provider"], "nvidia");
        assert_eq!(
            diagnostic["attempted_model"],
            "minimaxai/minimax-m3.1-flash"
        );
        assert_eq!(diagnostic["status"], 400);
        assert_eq!(diagnostic["classifier_rule"], "unclassified_400");
        assert_eq!(diagnostic.as_object().map(serde_json::Map::len), Some(5));
    }

    #[tokio::test]
    async fn exhausted_ambiguous_400_returns_sanitized_400_with_attempt_details() {
        let upstream_text = "secret prompt echoed by provider";
        let resp = decorate(
            AttemptOutcome::Failover {
                status: 400,
                provider: ProviderId::new("nvidia"),
                tried: 1,
                error_body: Bytes::from(upstream_text),
                retry_after: None,
                diagnostic: Some(AttemptDiagnostic {
                    provider: ProviderId::new("nvidia"),
                    model: Strng::from("minimaxai/minimax-m3.1-flash"),
                    attempt: 1,
                    status: 400,
                    rule: "unclassified_400",
                }),
            },
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            Stages {
                failures: FailureSink::none(),
                continuation: None,
                compression: "default;engines=-".to_owned(),
                cache_state: ar_cache::CacheState::Miss,
                cache_key: None,
                planned_target: None,
                cache: None,
                model: Strng::from("deep-stack"),
                cache_control: CacheControl::default(),
                meta: ar_tokens::ResponseMeta::default(),
                session_rejected: false,
            },
            &[],
        );
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let diagnostic: serde_json::Value =
            serde_json::from_str(&header_of(resp.headers(), ATTEMPT_DIAGNOSTIC_HEADER))
                .expect("diagnostic is JSON");
        assert_eq!(
            diagnostic["attempted_model"],
            "minimaxai/minimax-m3.1-flash"
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        assert!(!String::from_utf8_lossy(&body).contains(upstream_text));
    }

    #[test]
    fn names_the_last_attempted_model_even_when_nothing_served() {
        // AR-4: a retry exhausted its chain, so `model=` (what served) stays
        // `-` — honesty about the outcome. But the target that was *attempted*
        // and failed is known, so `last_model=` names it instead of dropping
        // attribution on the floor.
        let resp = decorate(
            AttemptOutcome::Retry {
                after: Duration::from_secs(3),
                provider: ProviderId::new("nvidia"),
                tried: 2,
                diagnostic: Some(ar_route::AttemptDiagnostic::new(
                    &ar_route::ProviderId::new("kilocode"),
                    "nvidia/nemotron-3.5-super-vl:free",
                    2,
                    402,
                    "quota_exhausted",
                )),
                quota: true,
            },
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            Stages {
                failures: FailureSink::none(),
                continuation: None,
                compression: "default;engines=-".to_owned(),
                cache_state: ar_cache::CacheState::Miss,
                cache_key: None,
                planned_target: None,
                cache: None,
                model: ar_route::Strng::from("primary-free"),
                cache_control: CacheControl::default(),
                meta: ar_tokens::ResponseMeta::default(),
                session_rejected: false,
            },
            &[],
        );
        let decision = header_of(resp.headers(), DECISION_HEADER);
        assert!(
            decision.contains("model=-"),
            "nothing served, so `model=` stays the placeholder the provider field uses: {decision}"
        );
        assert!(
            decision.contains("last_model=nvidia/nemotron-3.5-super-vl:free"),
            "the target that was attempted and failed is named: {decision}"
        );
    }

    /// The two terminal refusals of the attempt loop, side by side, on the
    /// headers alone.
    ///
    /// A lead-out finding from the audit: a spent allowance was answering 402
    /// (right, AR-2) but still carrying a `Retry-After` of up to ~20 hours
    /// (wrong). `Retry-After` is a promise that retrying *then* will work, and
    /// topping up a balance is not something time performs — the body was
    /// already saying "no retry within the advertised window can help", so the
    /// header and the body were giving the client opposite instructions, and the
    /// header is the one a client library acts on. A client that honoured it
    /// backed off twenty hours against a provider that was, and remained, usable
    /// the moment the balance was topped up.
    ///
    /// Both still publish when the window clears, so nothing is hidden: the
    /// throttle gets `Retry-After` because its window really does re-admit a
    /// probe, the exhaustion gets `ratelimit-reset` because that is the one
    /// claim it can honestly make.
    #[test]
    fn a_throttle_advertises_a_retry_after_but_an_exhausted_quota_does_not() {
        let stages = || Stages {
            failures: FailureSink::none(),
            continuation: None,
            compression: "default;engines=-".to_owned(),
            cache_state: ar_cache::CacheState::Miss,
            cache_key: None,
            planned_target: None,
            cache: None,
            model: Strng::from("deep-stack"),
            cache_control: CacheControl::default(),
            meta: ar_tokens::ResponseMeta::default(),
            session_rejected: false,
        };
        let throttle = decorate(
            AttemptOutcome::Retry {
                after: Duration::from_secs(30),
                provider: ProviderId::new("kilocode"),
                tried: 3,
                diagnostic: None,
                quota: false,
            },
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            stages(),
            &[],
        );
        assert_eq!(throttle.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(throttle.headers()["retry-after"], "30");

        let exhausted = decorate(
            AttemptOutcome::Retry {
                after: Duration::from_secs(71_200),
                provider: ProviderId::new("nvidia"),
                tried: 3,
                diagnostic: None,
                quota: true,
            },
            Arc::new(ar_route::Resilience::new()),
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            stages(),
            &[],
        );
        assert_eq!(exhausted.status(), StatusCode::PAYMENT_REQUIRED);
        assert!(
            exhausted.headers().get("retry-after").is_none(),
            "a spent balance is not a retry interval: no header, so no client backs off twenty hours"
        );
        assert_eq!(
            exhausted.headers()["ratelimit-reset"],
            "71200",
            "when the window does clear is still published, it is only the promise to retry that is withdrawn"
        );
        // The conditional headers are added to the shared builder, not a fresh
        // one: a `Builder::new()` here answers the request correctly but strips
        // every `x-ar-*` header the rest of `decorate` had already written,
        // and `x-ar-decision` is the one an operator reads to learn that the
        // *chain* refused rather than the gateway failing.
        assert!(
            exhausted
                .headers()
                .get(DECISION_HEADER)
                .is_some_and(|v| v.as_bytes().starts_with(b"strategy=priority;outcome=retry")),
            "the refusal still reports why it refused: {:?}",
            exhausted
                .headers()
                .get(DECISION_HEADER)
                .map(axum::http::HeaderValue::as_bytes)
        );
    }

    /// `chain_throttled` names each cooled leg and its remaining window.
    ///
    /// `Retry-After` advertises only the soonest window; the per-target rows
    /// are what let a client tell "wait 30s for leg A" from "leg B is out for
    /// another hour" — the distinction the 2026-12-18 agent loops could not
    /// make. Only legs with live cooldown state appear: a healthy sibling
    /// reports nothing rather than a zero.
    #[tokio::test]
    async fn chain_throttled_names_each_cooled_leg_and_its_window() {
        let resilience = Arc::new(ar_route::Resilience::new());
        resilience.lock_model(
            "kilocode",
            "meta/muse-ember-1.1:free",
            ar_route::LockReason::Throttled,
            Duration::from_secs(120),
        );
        let chain = vec![
            ar_route::ChainTarget::new(
                ProviderId::new("kilocode"),
                Strng::from("meta/muse-ember-1.1:free"),
            ),
            ar_route::ChainTarget::new(
                ProviderId::new("nvidia"),
                Strng::from("stepfun-ai/step-5-preview"),
            ),
        ];
        let resp = decorate(
            AttemptOutcome::Retry {
                after: Duration::from_secs(30),
                provider: ProviderId::new("kilocode"),
                tried: 0,
                diagnostic: None,
                quota: false,
            },
            resilience,
            false,
            Dialect::OpenAi,
            Strategy::Priority,
            Stages {
                failures: FailureSink::none(),
                continuation: None,
                compression: "default;engines=-".to_owned(),
                cache_state: ar_cache::CacheState::Miss,
                cache_key: None,
                planned_target: None,
                cache: None,
                model: Strng::from("deep-stack"),
                cache_control: CacheControl::default(),
                meta: ar_tokens::ResponseMeta::default(),
                session_rejected: false,
            },
            &chain,
        );
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("error is JSON");
        assert_eq!(json["error"]["reason"], "chain_throttled");
        let rows = json["error"]["cooldowns"]
            .as_array()
            .expect("cooldowns is an array");
        assert_eq!(
            rows.len(),
            1,
            "only the locked leg reports a window: {rows:?}"
        );
        assert_eq!(rows[0]["target"], "kilocode/meta/muse-ember-1.1:free");
        let secs = rows[0]["retry_after_secs"]
            .as_u64()
            .expect("retry_after_secs is a number");
        assert!(
            (100..=120).contains(&secs),
            "the window is the lock's remainder, not a fresh guess: {secs}"
        );
    }

    #[test]
    fn stamps_generation_speed_when_the_elapsed_time_allows_a_division() {
        let meta = ar_tokens::ResponseMeta::from_upstream(
            &ar_tokens::PricingTable::default(),
            "openai",
            "gpt-4o",
            &serde_json::json!({ "completion_tokens": 100 }),
        )
        .with_latency(Duration::from_secs(2));
        let headers = headers_for(meta, 1);
        assert_eq!(header_of(&headers, TOKENS_PER_SECOND_HEADER), "50.000");
    }

    #[test]
    fn stamps_a_prompt_count_the_provider_reported_without_completion() {
        let meta = ar_tokens::ResponseMeta::from_upstream(
            &ar_tokens::PricingTable::default(),
            "openai",
            "gpt-4o",
            &serde_json::json!({ "prompt_tokens": 120 }),
        );
        let headers = headers_for(meta, 1);
        assert_eq!(header_of(&headers, TOKENS_IN_HEADER), "120");
    }

    #[test]
    fn omits_generation_speed_when_the_elapsed_time_was_zero() {
        // A `0` would read as instant, and a client dividing by it would report
        // nonsense rather than nothing.
        let headers = headers_for(ar_tokens::ResponseMeta::default(), 1);
        assert!(!headers.contains_key(TOKENS_PER_SECOND_HEADER));
    }

    #[test]
    fn records_attempt_provenance_from_the_response_header_without_provider_text() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("ledger opens"),
        ));
        let state = Components {
            ledger: Some(Arc::clone(&ledger)),
            ..Components::unconfigured(one_provider_config())
        }
        .into_state();
        let diagnostic = serde_json::json!({
            "attempt": 1,
            "provider": "nvidia",
            "attempted_model": "minimaxai/minimax-m3.1-flash",
            "status": 400,
            "classifier_rule": "unclassified_400"
        })
        .to_string();
        let response = Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(
                DECISION_HEADER,
                "strategy=priority;outcome=retry;provider=quota-source;model=-",
            )
            .header(ATTEMPT_DIAGNOSTIC_HEADER, diagnostic)
            .extension(FailNote("upstream request rejected".to_owned()))
            .body(axum::body::Body::empty())
            .expect("response builds");

        note_failure(&state, &response, Some("key-id"), || {
            "deep-stack".to_owned()
        });

        let filter = ar_tokens::LogFilter {
            days: 365,
            model: None,
            provider: None,
            errors_only: true,
            limit: 10,
            offset: 0,
        };
        let rows = ledger
            .lock()
            .expect("ledger lock")
            .log(&filter)
            .expect("failure row");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].provider, "nvidia");
        assert_eq!(rows[0].model, "deep-stack");
        assert_eq!(rows[0].attempted_model, "minimaxai/minimax-m3.1-flash");
        assert_eq!(rows[0].attempt, 1);
        assert_eq!(rows[0].attempt_status, 400);
        assert_eq!(rows[0].classifier_rule, "unclassified_400");
        assert_eq!(rows[0].error, "upstream request rejected");
    }

    #[test]
    fn stamps_a_cost_that_matches_the_ledger_row() {
        // The claim the whole surface rests on: what a client is told and what an
        // operator reads out of `ar cost-report` are one arithmetic, not two.
        let ledger = ar_tokens::Ledger::open_in_memory().expect("ledger");
        let meta = record_million_token_completion(&ledger);
        let mut report = ledger.report(1).expect("report");
        let row = report.rows.remove(0);
        assert_eq!(
            header_of(&headers_for(meta, 1), RESPONSE_COST_HEADER),
            row.cost_usd.as_decimal_string()
        );
    }

    #[test]
    fn stamps_a_token_count_that_matches_the_ledger_row() {
        // Completion-only usage, so the ledger's `total_tokens` *is* the prompt
        // count and the two can be compared without widening `LedgerRow`.
        let ledger = ar_tokens::Ledger::open_in_memory().expect("ledger");
        let meta = ledger
            .record_response(
                &ar_tokens::Who {
                    key_id: "k1",
                    provider: "openai",
                    model: "gpt-4o",
                    combo: "",
                },
                &serde_json::json!({ "prompt_tokens": 1_000_000 }),
                1_700_000_000,
                &priced_table(),
                0,
                0,
            )
            .expect("record");
        let mut report = ledger.report(1).expect("report");
        let row = report.rows.remove(0);
        assert_eq!(
            header_of(&headers_for(meta, 1), TOKENS_IN_HEADER),
            row.total_tokens.to_string()
        );
    }

    fn priced_table() -> ar_tokens::PricingTable {
        let mut t = ar_tokens::PricingTable::default();
        t.set(
            "openai",
            "gpt-4o",
            ar_tokens::Prices {
                input_micros_per_mtok: 2_500_000,
                output_micros_per_mtok: 10_000_000,
            },
        );
        t
    }

    fn record_million_token_completion(ledger: &ar_tokens::Ledger) -> ar_tokens::ResponseMeta {
        ledger
            .record_response(
                &ar_tokens::Who {
                    key_id: "k1",
                    provider: "openai",
                    model: "gpt-4o",
                    combo: "",
                },
                &serde_json::json!({ "prompt_tokens": 1_000_000, "completion_tokens": 1_000_000 }),
                1_700_000_000,
                &priced_table(),
                0,
                0,
            )
            .expect("record")
    }

    #[test]
    fn a_combo_target_carries_neutral_signals_by_default() {
        let t = ComboTarget::new(ProviderId::new("p"), "m");
        assert_eq!((t.input_usd_per_mtok, t.weight, t.quota), (None, 1, None));
    }

    // --- /v1/models card shape -----------------------------------------

    #[test]
    fn a_card_carries_the_openai_shape_plus_the_upstream_name() {
        let card = ModelCard::new("openai", "gpt-4o-mini");
        let got = card_json(&card);
        assert_eq!(got["id"], "openai/gpt-4o-mini");
        assert_eq!(got["object"], "model");
        assert_eq!(got["owned_by"], "openai");
        assert_eq!(got["ar_upstream_model"], "gpt-4o-mini");
    }

    #[test]
    fn a_card_carries_a_context_window_a_discovery_client_can_use() {
        // The bug this pins: `/v1/models` cards shipped without
        // `context_length`, and omp's `openai-models-list` provider drops every
        // card that omits one. ar answered 9715 models and omp registered
        // none of them — the provider appeared empty. A missing field does not
        // under-report a model here, it deletes it.
        let got = card_json(&ModelCard::new("openai", "gpt-4o-mini"));
        let ctx = got["context_length"]
            .as_u64()
            .expect("context_length must be a number a client can size a request with");
        assert!(
            ctx >= 128_000,
            "a card reporting {ctx} tokens is smaller than any real agent prompt"
        );
    }

    #[test]
    fn every_card_carries_its_lane_so_a_picker_can_filter_decisions_out() {
        // `lane` is always emitted, like `context_length`: a discovery-driven
        // harness keeps decision models out of a streaming picker by reading
        // this field, and a card that omitted it would be indistinguishable
        // from a chat card and land in the picker — where a chat request
        // against it fails with `all providers failed`.
        let chat = card_json(&ModelCard::new("openai", "gpt-4o-mini"));
        assert_eq!(chat["lane"], serde_json::json!("chat"));

        let mut decision = ModelCard::new("decide", "decide");
        decision.lane = crate::models::Lane::Decision;
        let decision = card_json(&decision);
        assert_eq!(decision["lane"], serde_json::json!("decision"));
    }

    #[test]
    fn an_unknown_provider_still_reports_the_conservative_window() {
        // Never zero and never omitted: `0` reads as "no context" to a client
        // that then refuses the model, which is the same failure as the field
        // being absent, one step further from the cause.
        let card = ModelCard::new("no-such-provider", "m");
        assert_eq!(card.context_length, ModelCard::UNKNOWN_CONTEXT);
        let got = card_json(&card);
        assert_eq!(got["context_length"], ModelCard::UNKNOWN_CONTEXT);
    }

    #[test]
    fn a_discovered_figure_wins_over_the_provider_ceiling() {
        // The 128K complaint, pinned at its source. `openai`'s provider ceiling
        // is 1.05M, which is the *largest* window any of its models offers, so a
        // per-model card built from it over-reports every smaller model. The
        // figure models.dev published for this one model is the answer.
        let discovered = ar_registry::discovery::DiscoveredModel {
            context_length: 128_000,
            max_output_tokens: 16_384,
            input_image: true,
        };
        let card = ModelCard::with_discovered("openai", "gpt-4o", Some(discovered));
        assert_eq!(
            card.context_length, 128_000,
            "not the 1.05M provider ceiling"
        );
        assert_eq!(card.max_output_tokens, 16_384);
        assert!(card.input_image);
    }

    #[test]
    fn a_discovered_zero_falls_through_rather_than_reporting_zero() {
        // models.dev omits `limit` for a model declaring no ceiling. Reporting
        // that 0 verbatim reads as "no context" and makes a client drop the
        // model — the same failure as omitting the field, so it must fall
        // through to the same lookups the non-discovered path uses.
        let card = ModelCard::with_discovered(
            "openai",
            "gpt-4o",
            Some(ar_registry::discovery::DiscoveredModel::default()),
        );
        assert!(card.context_length > 0, "a client would refuse a 0 window");
    }

    #[test]
    fn a_discovered_output_ceiling_reaches_the_wire() {
        // A card that knows how much a model can answer should say so; the field
        // is omitted rather than zeroed when nothing declares it, because a zero
        // maximum is a claim and no model has one.
        let with_out = ModelCard::with_discovered(
            "p",
            "m",
            Some(ar_registry::discovery::DiscoveredModel {
                context_length: 1000,
                max_output_tokens: 999,
                input_image: false,
            }),
        );
        assert_eq!(card_json(&with_out)["max_output_tokens"], 999);
        assert_eq!(card_json(&with_out)["input_image"], false);

        let bare = ModelCard::new("no-such-provider", "m");
        let got = card_json(&bare);
        assert!(
            got.get("max_output_tokens").is_none(),
            "an unknown ceiling must be omitted, not reported as 0: {got}"
        );
    }

    #[test]
    fn a_card_dates_itself_from_the_registry_snapshot_build() {
        // Not a per-model timestamp: the snapshot is the thing being dated, and
        // inventing a per-model date would be a number nothing on disk backs.
        let got = card_json(&ModelCard::new("p", "m"));
        assert_eq!(got["created"], ar_registry::BUILT_AT);
        assert_ne!(got["created"], 0, "build.rs did not stamp the build time");
    }

    #[test]
    fn a_card_declares_no_permissions_and_is_its_own_root() {
        // Auth here is one bearer gate for the whole server, so no card grants a
        // per-model scope, and a catalog card is never an alias of another one.
        let got = card_json(&ModelCard::new("p", "m"));
        assert_eq!(got["permission"], serde_json::json!([]));
        assert_eq!(got["root"], got["id"]);
    }

    // --- HEAD /v1/models ----------------------------------------------

    #[tokio::test]
    async fn head_models_is_200_with_no_body() {
        let resp = models_head(
            State(state(vec![])),
            axum::extract::OriginalUri("/v1/models".parse().expect("uri")),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(resp.status(), 200);
        assert_eq!(
            resp.headers()["content-type"],
            "application/json",
            "the probe must still advertise the media type it would have sent"
        );
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body reads");
        assert!(body.is_empty(), "HEAD returned {} bytes", body.len());
    }

    // --- GET /v1/status -----------------------------------------------

    #[tokio::test]
    async fn status_reports_providers_and_combos_as_json() {
        let resp = status(
            State(routed()),
            axum::extract::OriginalUri("/v1/status".parse().expect("uri")),
            HeaderMap::new(),
        )
        .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads"),
        )
        .expect("status body is JSON");
        // The fixture's one provider and one combo must both be named: the
        // endpoint exists so "why is the chain throttled" is answerable
        // without the panel.
        assert_eq!(body["providers"][0]["provider"], "p");
        assert_eq!(body["providers"][0]["breaker"], "closed");
        assert_eq!(body["combos"][0]["id"], "m");
        assert_eq!(body["combos"][0]["targets"][0]["provider"], "p");
        assert_eq!(body["cooling"], 0);
    }

    #[tokio::test]
    async fn status_names_a_locked_model_and_its_remaining_window() {
        let state = routed();
        state.resilience.lock_model(
            "p",
            "m",
            ar_route::LockReason::Throttled,
            std::time::Duration::from_secs(90),
        );
        let resp = status(
            State(state),
            axum::extract::OriginalUri("/v1/status".parse().expect("uri")),
            HeaderMap::new(),
        )
        .await;
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads"),
        )
        .expect("status body is JSON");
        let locks = &body["providers"][0]["locks"];
        assert_eq!(locks[0]["model"], "m");
        assert!(locks[0]["remaining_secs"].as_u64().unwrap_or(0) > 0);
        assert_eq!(locks[0]["failures"], 1);
    }

    // --- GET /v1/models/{model} ---------------------------------------

    #[tokio::test]
    async fn serves_the_card_for_a_known_id() {
        let card = ModelCard::new("openai", "gpt-4o-mini");
        let state = state(vec![card.clone()]);
        let uri = format!("/v1/models/{}", card.id);
        let resp = model(
            State(state),
            axum::extract::OriginalUri(uri.parse().expect("uri")),
            HeaderMap::new(),
            Path(card.id.clone()),
        )
        .await;
        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads"),
        )
        .expect("single-model body is JSON");
        assert_eq!(body, card_json(&card), "one id, one card, one shape");
    }

    #[tokio::test]
    async fn answers_an_unknown_id_with_model_not_found() {
        let state = state(vec![ModelCard::new("openai", "gpt-4o-mini")]);
        let resp = model(
            State(state),
            axum::extract::OriginalUri("/v1/models/gpt-4o".parse().expect("uri")),
            HeaderMap::new(),
            Path("gpt-4o".to_owned()),
        )
        .await;
        assert_eq!(resp.status(), 404);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "model_not_found");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("gpt-4o"),
            "the miss must name what was asked for: {body}"
        );
    }

    // --- error envelope ------------------------------------------------

    /// Reads a response's body as JSON.
    async fn body_of(resp: Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads"),
        )
        .expect("error body is JSON")
    }

    #[tokio::test]
    async fn an_error_carries_a_type_alongside_its_code() {
        let body = body_of(error_because(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "credential_rejected",
            "nope",
        ))
        .await;
        assert_eq!(body["error"]["type"], "authentication_error");
        assert_eq!(body["error"]["code"], "invalid_api_key");
        assert_eq!(body["error"]["reason"], "credential_rejected");
        assert_eq!(body["error"]["message"], "nope");
    }

    #[tokio::test]
    async fn an_error_omits_a_reason_it_does_not_have() {
        // The reference emits `reason: undefined` for the cases it has no finer
        // cause for, which serializes to an absent key. Emitting `null` instead
        // would make every client that does `if ("reason" in error)` take the
        // wrong branch.
        let body = body_of(error(StatusCode::SERVICE_UNAVAILABLE, "no provider")).await;
        assert_eq!(body["error"]["code"], "request_rejected");
        assert!(
            body["error"].get("reason").is_none(),
            "an absent reason must be absent, not null: {body}"
        );
    }

    #[test]
    fn the_type_matches_the_status_it_was_built_for() {
        // One table, not a per-call-site choice: a 404 labelled
        // `invalid_request_error` teaches a client to ignore the field.
        assert_eq!(kind_for(StatusCode::BAD_REQUEST), "invalid_request_error");
        assert_eq!(kind_for(StatusCode::UNAUTHORIZED), "authentication_error");
        assert_eq!(kind_for(StatusCode::NOT_FOUND), "not_found");
        assert_eq!(
            kind_for(StatusCode::UNSUPPORTED_MEDIA_TYPE),
            "invalid_request_error"
        );
        assert_eq!(kind_for(StatusCode::TOO_MANY_REQUESTS), "rate_limit_error");
        assert_eq!(kind_for(StatusCode::BAD_GATEWAY), "server_error");
    }

    // --- unknown-route fallback ----------------------------------------

    #[tokio::test]
    async fn an_unknown_path_is_a_json_404_that_carries_the_path() {
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .uri("/v1/chat/completionz")
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = not_found(req).await;
        assert_eq!(resp.status(), 404);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "unknown_route");
        assert_eq!(body["error"]["type"], "not_found");
        assert_eq!(
            body["error"]["path"], "/v1/chat/completionz",
            "a client that parsed nothing must at least learn which path failed: {body}"
        );
    }

    // --- 415 guard ------------------------------------------------------

    fn post_with_content_type(value: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = value {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        headers
    }

    #[test]
    fn refuses_a_body_that_is_not_json() {
        let resp = require_json(&post_with_content_type(Some("text/plain")))
            .expect("text/plain is not a JSON route's media type");
        assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    #[test]
    fn refuses_a_body_with_no_declared_content_type() {
        // "I did not say" is not "I said JSON", and the 400 this would otherwise
        // become reads as a syntax error rather than a missing header.
        assert!(require_json(&post_with_content_type(None)).is_some());
    }

    #[test]
    fn admits_json_with_a_charset_parameter() {
        // The parameter is not a different media type; refusing it would break
        // every client that sets a charset, which is most of them.
        assert!(
            require_json(&post_with_content_type(Some(
                "application/json; charset=utf-8"
            )))
            .is_none()
        );
    }

    #[test]
    fn admits_json_regardless_of_case() {
        assert!(require_json(&post_with_content_type(Some("Application/JSON"))).is_none());
    }

    // --- Accept forces streaming ---------------------------------------

    fn accept(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_str(value).expect("header value"),
        );
        headers
    }

    #[test]
    fn a_pure_sse_accept_header_opts_into_streaming() {
        assert!(accept_forces_stream(&accept("text/event-stream")));
    }

    #[test]
    fn an_accept_header_naming_both_json_and_sse_stays_json() {
        // The OpenAI and Vercel AI SDK non-stream signature. Streaming this one
        // hands the client a body it cannot parse.
        assert!(!accept_forces_stream(&accept(
            "application/json, text/event-stream"
        )));
    }

    #[test]
    fn a_wildcard_accept_header_does_not_opt_into_streaming() {
        assert!(!accept_forces_stream(&accept("*/*")));
    }

    #[test]
    fn an_explicit_stream_false_is_a_declaration_too() {
        // The body is the client's own statement; `Accept` is only a fallback for
        // a body that said nothing, so the two signals have to be distinguishable
        // and this is the pair that decides it.
        assert!(declares_stream(&Bytes::from_static(
            br#"{"model":"m","stream":false}"#
        )));
    }

    #[test]
    fn a_body_that_says_nothing_about_stream_does_not_declare_it() {
        assert!(!declares_stream(&Bytes::from_static(br#"{"model":"m"}"#)));
    }

    #[test]
    fn an_explicit_null_stream_does_not_declare_it() {
        // What a client that builds its body programmatically sends for "unset".
        // Reading it as a declaration would refuse the `Accept` opt-in to a client
        // that never opted out of it.
        assert!(!declares_stream(&Bytes::from_static(
            br#"{"model":"m","stream":null}"#
        )));
    }

    #[test]
    fn an_explicit_stream_true_is_a_declaration() {
        assert!(declares_stream(&Bytes::from_static(
            br#"{"model":"m","stream":true}"#
        )));
    }

    // --- keepalive frames ----------------------------------------------

    #[test]
    fn the_responses_terminator_is_its_own_completed_event() {
        // Responses discriminates on a `type` inside the payload, so the
        // terminator is the completed event rather than a terminator line.
        assert!(!completion_seen(Dialect::Responses, b"data: [DONE]\n\n"));
        assert!(completion_seen(
            Dialect::Responses,
            b"data: {\"type\":\"response.completed\"}\n\n"
        ));
    }

    #[test]
    fn the_anthropic_terminator_is_its_own_stop_event() {
        // Not `data: [DONE]`, which is the OpenAI spelling: an Anthropic stream
        // that ends on the wrong terminator is a stream that ended wrong.
        assert!(completion_seen(
            Dialect::Anthropic,
            b"event: message_stop\ndata: {}\n\n"
        ));
        assert!(!completion_seen(Dialect::Anthropic, b"data: [DONE]\n\n"));
    }

    #[test]
    fn the_anthropic_keepalive_is_a_real_ping_event() {
        // The load-bearing assertion in the whole keepalive design: an SSE
        // comment is invisible to the client whose watchdog this exists for.
        let frame = Dialect::Anthropic
            .keepalive()
            .expect("anthropic has a keepalive");
        assert!(
            frame.starts_with("event: ping"),
            "not a real event: {frame}"
        );
        assert!(
            !frame.contains(": keepalive"),
            "a comment is not a ping: {frame}"
        );
    }

    #[test]
    fn the_anthropic_truncation_error_is_a_real_error_event() {
        // The same reasoning as the ping: the Anthropic spec defines
        // `event: error`, and a comment carrying an error reaches no client.
        let frame = Dialect::Anthropic
            .stream_error()
            .expect("anthropic names truncation");
        assert!(
            frame.starts_with("event: error"),
            "not a real event: {frame}"
        );
    }

    #[test]
    fn the_openai_chat_frames_never_emit_an_event_line() {
        // A line-based parser drops an unrecognised `event:` line and desyncs on
        // the `data:` after it, which loses the error the client needed. Both
        // frames, not just the keepalive.
        for frame in [
            Dialect::OpenAi.keepalive().expect("openai has a keepalive"),
            Dialect::OpenAi
                .stream_error()
                .expect("openai names truncation"),
        ] {
            assert!(
                !frame.contains("event:"),
                "an OpenAI frame emitted an event: {frame}"
            );
        }
    }

    #[test]
    fn the_responses_keepalive_is_a_real_in_progress_event() {
        // A Responses client discriminates on `type` inside the payload, so
        // "still working" has to be spelled `response.in_progress` rather than a
        // comment the parser skips.
        let frame = Dialect::Responses
            .keepalive()
            .expect("responses has a keepalive");
        assert!(
            frame.contains("\"type\":\"response.in_progress\""),
            "not an in-progress event: {frame}"
        );
        assert!(
            !frame.contains(": keepalive"),
            "a comment is not an event: {frame}"
        );
        // The payload must not look like a finished answer, or a client renders
        // content this server invented.
        assert!(frame.contains("\"status\":\"in_progress\""), "{frame}");
        assert!(frame.contains("\"output\":[]"), "{frame}");
    }

    #[test]
    fn the_openai_keepalive_is_an_inert_chunk() {
        // A comment is invisible to a client that resets its first-token
        // watchdog on decoded frames, which is every OpenAI-compatible client
        // ar is the front door for. So the frame is a real chunk — but one that
        // cannot be mistaken for answer text.
        let frame = Dialect::OpenAi.keepalive().expect("openai has a keepalive");
        assert!(
            frame.starts_with("data: "),
            "an OpenAI keepalive must be a decodable frame: {frame}"
        );
        let payload = frame
            .trim_start_matches("data: ")
            .trim_end()
            .trim_end_matches('\n');
        let chunk: serde_json::Value = serde_json::from_str(payload)
            .unwrap_or_else(|e| panic!("keepalive is not a decodable chunk: {e}"));
        assert_eq!(chunk["object"], "chat.completion.chunk");
        let choice = &chunk["choices"][0];
        assert_eq!(
            choice["delta"],
            serde_json::json!({}),
            "a keepalive that carries a delta would be concatenated into the answer"
        );
        assert!(
            choice["finish_reason"].is_null(),
            "a non-null finish_reason reads as a terminated stream: {frame}"
        );
    }

    #[test]
    fn ollama_gets_no_sse_frames() {
        // Its stream is NDJSON, so a keepalive would have to be a JSON line and
        // inventing one would be inventing a wire format.
        assert!(Dialect::Ollama.keepalive().is_none());
        assert!(Dialect::Ollama.stream_error().is_none());
        assert!(Dialect::Ollama.terminator().is_none());
    }

    #[test]
    fn every_dialect_maps_to_the_path_its_dialect_is_parsed_by() {
        // The route string is both the router's path and the translator's dialect
        // selector, so a mismatch is a 400 on every request to that route.
        for (dialect, path) in [
            (Dialect::OpenAi, "/v1/chat/completions"),
            (Dialect::Anthropic, "/v1/messages"),
            (Dialect::Responses, "/v1/responses"),
            (Dialect::Ollama, "/api/chat"),
        ] {
            assert_eq!(dialect.route(), path);
            // A body this dialect accepts, so the path is proven to name a
            // registered dialect rather than just a plausible-looking string.
            let probe: &[u8] = match dialect {
                Dialect::Responses => br#"{"model":"m","input":"hi"}"#,
                Dialect::Ollama => br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                Dialect::Anthropic => {
                    br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#
                }
                Dialect::OpenAi => br#"{"model":"m","messages":[]}"#,
                // Never reached: Gemini is not in the list above because its
                // route is dynamic and `to_canonical_for_route` does not
                // serve it. The arm exists for exhaustiveness only.
                Dialect::Gemini => br#"{"contents":[]}"#,
            };
            assert!(
                crate::translate::to_canonical_for_route(path, probe).is_ok(),
                "{path} is not a registered dialect"
            );
        }
    }

    #[test]
    fn a_stream_error_frame_never_carries_a_credential() {
        // The frames are synthesised here, not relayed, so they can only ever
        // contain what is written above — asserted so a future frame that quotes
        // an upstream body cannot slip a credential in.
        for dialect in [Dialect::OpenAi, Dialect::Anthropic, Dialect::Responses] {
            let frame = dialect
                .stream_error()
                .expect("sse dialects name truncation");
            assert!(frame.contains("stream_error"), "{dialect:?}: {frame}");
            assert!(!frame.contains("Bearer"), "{dialect:?}: {frame}");
        }
    }

    #[test]
    fn a_done_marker_is_recognised_inside_a_frame() {
        assert!(completion_seen(Dialect::OpenAi, b"data: [DONE]\n\n"));
        assert!(!completion_seen(Dialect::OpenAi, b"data: {}\n\n"));
        // A partial marker is not a completion on its own; the window in the
        // relay is what joins it to the bytes that follow (docs/22, B3).
        assert!(!completion_seen(Dialect::OpenAi, b"data: [DO"));
        // Answer text that spells the marker is preceded by its own text, not a
        // line break, so it is not a frame boundary.
        assert!(!completion_seen(
            Dialect::OpenAi,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"x data: [DONE]\"}}]}\n\n"
        ));
    }

    #[test]
    fn a_finish_reason_string_completes_an_openai_stream() {
        // docs/22, B2: a completed answer that closes without `[DONE]`.
        assert!(completion_seen(
            Dialect::OpenAi,
            b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"
        ));
        // `json.dumps` writes a space after the colon; the marker must not depend
        // on the encoder.
        assert!(completion_seen(
            Dialect::OpenAi,
            b"data: {\"choices\": [{\"finish_reason\": \"length\"}]}\n\n"
        ));
    }

    #[test]
    fn a_gemini_finish_reason_completes_a_raw_relayed_stream() {
        // A Gemini stream is relayed as Google sends it (docs/22, D6); its final
        // frame carries `finishReason` as a string.
        assert!(completion_seen(
            Dialect::OpenAi,
            b"data: {\"candidates\":[{\"finishReason\": \"STOP\"}]}\n\n"
        ));
        assert!(!completion_seen(
            Dialect::OpenAi,
            b"data: {\"candidates\":[{\"finishReason\":null}]}\n\n"
        ));
    }

    #[test]
    fn a_null_finish_reason_is_not_a_completion() {
        assert!(!completion_seen(
            Dialect::OpenAi,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n"
        ));
    }

    #[test]
    fn an_escaped_finish_reason_in_answer_text_is_not_a_completion() {
        // The answer spells the key; JSON writes the quotes as `\"`, which never
        // matches the unescaped key.
        assert!(!completion_seen(
            Dialect::OpenAi,
            b"data: {\"choices\":[{\"delta\":{\"content\":\"\\\"finish_reason\\\":\\\"stop\\\"\"}}]}\n\n"
        ));
    }

    /// Drains a relay to a `Vec<String>`, one entry per frame.
    async fn drain(keepalive: Keepalive, chunks: Vec<Bytes>) -> Vec<String> {
        use futures::StreamExt;
        let stream: ar_route::ChunkStream = Box::pin(futures::stream::iter(chunks));
        keepalive
            .relay(stream, "p", "m")
            .map(|item| {
                String::from_utf8(item.expect("infallible").to_vec()).expect("frames are UTF-8")
            })
            .collect()
            .await
    }

    #[tokio::test]
    async fn a_finished_answer_without_done_is_not_named_truncated() {
        // docs/22, B2: the upstream sent its finish frame and closed. Nothing is
        // added after the answer.
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![
                Bytes::from_static(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n"),
                Bytes::from_static(b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
            ],
        )
        .await;
        assert_eq!(
            frames.len(),
            2,
            "no error after a finished answer: {frames:?}"
        );
        assert!(!frames.iter().any(|f| f.contains("stream_error")));
    }

    #[tokio::test]
    async fn a_done_marker_split_across_chunks_names_nothing() {
        // docs/22, B3: `[DONE]` arrives as two writes. The relay must see the
        // whole marker, so no error follows it.
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![
                Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                ),
                Bytes::from_static(b"data: [DO"),
                Bytes::from_static(b"NE]\n\n"),
            ],
        )
        .await;
        assert_eq!(frames.len(), 3, "{frames:?}");
        assert!(
            !frames.iter().any(|f| f.contains("stream_error")),
            "{frames:?}"
        );
    }

    #[tokio::test]
    async fn a_finish_reason_split_across_chunks_completes_the_stream() {
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![
                Bytes::from_static(b"data: {\"choices\":[{\"finish_reason\":\""),
                Bytes::from_static(b"stop\"}]}\n\n"),
            ],
        )
        .await;
        assert!(
            !frames.iter().any(|f| f.contains("stream_error")),
            "{frames:?}"
        );
    }

    #[tokio::test]
    async fn a_real_cut_mid_answer_is_still_named_in_band() {
        // Nothing marks the end: no `[DONE]`, no finish reason. The client must
        // still learn the stream was cut.
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"part\"}}]}\n\n",
            )],
        )
        .await;
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert!(frames[1].contains("stream_error"), "{frames:?}");
    }

    /// An interval long enough that a relay over an already-complete stream
    /// never waits for one. The idle-path test below uses a short one instead.
    const NOWAIT: Duration = Duration::from_secs(3600);

    #[tokio::test]
    async fn a_stream_that_ends_without_its_terminator_is_named_in_band() {
        // The client is now waiting on a frame that is never coming, and the
        // connection closed cleanly so no error is visible. Without this frame it
        // waits until its own read times out and reports nothing.
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![Bytes::from_static(b"data: {\"delta\":{}}\n\n")],
        )
        .await;
        assert_eq!(
            frames.len(),
            2,
            "one relayed frame plus the error: {frames:?}"
        );
        assert!(
            frames[1].contains("stream_error"),
            "no in-band error: {frames:?}"
        );
    }

    #[tokio::test]
    async fn a_stream_that_ends_with_its_terminator_gets_no_error_frame() {
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![
                Bytes::from_static(b"data: {\"delta\":{}}\n\n"),
                Bytes::from_static(b"data: [DONE]\n\n"),
            ],
        )
        .await;
        assert_eq!(
            frames.len(),
            2,
            "a terminated stream gained a frame: {frames:?}"
        );
        assert!(
            frames[1].contains("[DONE]"),
            "the terminator was not relayed: {frames:?}"
        );
    }

    /// A chat POST to any dialect's own path — the same shape as [`chat`] with
    /// the route swapped.
    fn post_to(path: &str, body: &str) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("POST")
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_owned()))
            .expect("request builds")
    }

    /// The single usage row a drained ledger holds, or none.
    ///
    /// Every stream test here records at most one reply, so "the report" is the
    /// clearest way to say "exactly the row this test claims and no more".
    fn only_row(ledger: &Mutex<ar_tokens::Ledger>) -> Option<ar_tokens::LedgerRow> {
        let report = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(10)
            .expect("report");
        let mut rows = report.rows;
        (rows.len() == 1).then(|| rows.remove(0))
    }

    #[tokio::test]
    async fn a_streamed_reply_records_its_usage_when_the_stream_completes() {
        // The half of the wave D split this closes: frames relay untouched —
        // the byte identity below is asserted, not assumed — and the usage the
        // final frame carried lands in the ledger under the same accounting
        // name the non-streaming arm uses.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let chunks = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n",
            "data: [DONE]\n\n",
        ];
        let exec = Arc::new(CannedExec(chunks.to_vec()));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let trace_id = resp
            .headers()
            .get(crate::app::TRACE_HEADER)
            .and_then(|value| value.to_str().ok())
            .expect("trace header")
            .to_owned();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("stream drains");
        assert_eq!(
            body.as_ref(),
            chunks.concat().as_bytes(),
            "the tee must relay the upstream's exact bytes"
        );
        let row = only_row(&ledger).expect("the streamed usage was recorded");
        // The row stores the sum; the prompt/completion split is pinned by the
        // `usage_from_frames` unit tests below.
        assert_eq!(row.total_tokens, 18);
        assert_eq!(row.key_id, "anonymous");
        assert_eq!(row.provider, "p");
        assert_eq!(row.model, "m");
        let ledger = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let correlation = ledger
            .usage_correlation(1)
            .expect("correlation read")
            .expect("usage row");
        assert_eq!(correlation.trace_id.as_deref(), Some(trace_id.as_str()));
        let dispatch_seq = correlation.serving_dispatch_seq.expect("serving dispatch");
        let dispatches = ledger
            .dispatches_for_chain(&trace_id, correlation.chain_id.as_deref().expect("chain"))
            .expect("chain dispatches");
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].record.dispatch_seq, dispatch_seq);
        assert_eq!(
            dispatches[0].record.outcome,
            ar_tokens::DispatchOutcome::Succeeded
        );
    }

    #[tokio::test]
    async fn a_stream_without_a_usage_frame_records_nothing() {
        // An OpenAI stream that did not opt into `include_usage` carries no
        // counts in-band; the honest entry is none, not an estimate.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(CannedExec(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        drain_body(resp).await;
        let report = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(10)
            .expect("report");
        assert!(
            report.rows.is_empty(),
            "a usage-free stream recorded {report:?}"
        );
    }

    #[tokio::test]
    async fn a_streamed_reply_records_its_usage_when_the_usage_frame_is_split() {
        // The first bug: `reqwest` yields at network-chunk boundaries, which
        // are not SSE-event boundaries, so the usage frame can straddle two
        // chunks. The old shape kept whole chunks, so a split frame was never
        // parsed and the ledger recorded nothing for a reply that had sent
        // its counts.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let chunks = [
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"",
            "completion_tokens\":7}}\n\n",
            "data: [DONE]\n\n",
        ];
        let exec = Arc::new(CannedExec(chunks.to_vec()));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("stream drains");
        assert_eq!(
            body.as_ref(),
            chunks.concat().as_bytes(),
            "the tee must relay the upstream's exact bytes"
        );
        let row = only_row(&ledger).expect("the split usage frame was recorded");
        assert_eq!(row.total_tokens, 18);
    }

    #[tokio::test]
    async fn a_streamed_reply_records_its_usage_behind_a_tail_of_keepalives() {
        // The second bug: the old shape kept a window of the last two frames,
        // so an upstream that sent its usage and then a tail of keepalives
        // evicted the usage before the stream ended, and the ledger recorded
        // nothing. The usage frame stays the last one seen, however many
        // frames follow it.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let chunks = vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: [DONE]\n\n",
        ];
        let exec = Arc::new(CannedExec(chunks));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the usage frame survived the tail");
        assert_eq!(row.total_tokens, 18);
    }

    #[tokio::test]
    async fn an_anthropic_stream_records_the_usage_its_openai_upstream_reports() {
        // The OpenAI upstream reports its counts on the chunk after the finish
        // reason. The re-frame carries them in `message_delta`, and the tee
        // composes that with the input count, which `message_start` cannot know.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(CannedExec(vec![
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":21,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            post_to(
                "/v1/messages",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the composed usage was recorded");
        assert_eq!(row.total_tokens, 26);
    }

    #[tokio::test]
    async fn a_responses_stream_records_the_completed_events_usage() {
        // The re-framed `response.completed` carries the usage the OpenAI upstream
        // reported on its last chunk, and that frame is the tail the tee keeps.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(CannedExec(vec![
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            post_to(
                "/v1/responses",
                "{\"model\":\"m\",\"input\":\"hi\",\"stream\":true}",
            ),
        )
        .await;
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the completed response's usage was recorded");
        assert_eq!(row.total_tokens, 5);
    }

    #[tokio::test]
    async fn a_truncated_responses_stream_records_the_usage_it_sent() {
        // A stream cut off by the model's length limit ends on
        // `response.incomplete` rather than `response.completed`. The usage
        // the upstream did send rides in that event too: the counts of a
        // truncated reply are still the counts of a served reply, and the
        // ledger must not go blank for one whose finish reason happened to
        // be `length`.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(CannedExec(vec![
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"length\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            post_to(
                "/v1/responses",
                "{\"model\":\"m\",\"input\":\"hi\",\"stream\":true}",
            ),
        )
        .await;
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the incomplete response's usage was recorded");
        assert_eq!(row.total_tokens, 5);
    }

    #[tokio::test]
    async fn an_ollama_stream_records_the_final_counts() {
        // The OpenAI upstream's usage chunk becomes the one `done:true` line,
        // which carries both counts at its root; the tee reads that spelling.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(CannedExec(vec![
            "data: {\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4}}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            post_to(
                "/api/chat",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the final counts were recorded");
        assert_eq!(row.total_tokens, 13);
    }

    /// [`routed_under`] with the one provider speaking `wire`, as `zenmux-free`
    /// (Anthropic) and `grok-cli` (Responses) do.
    fn routed_on_wire(exec: Arc<dyn ArExec>, wire: ar_registry::WireFormat) -> AppState {
        let mut config = one_provider_config();
        config.providers = config
            .providers
            .into_iter()
            .map(|p| p.with_wire_format(wire))
            .collect();
        Components {
            exec,
            ..Components::unconfigured(config)
        }
        .into_state()
    }

    #[tokio::test]
    async fn openai_chat_should_answer_in_the_openai_shape_for_an_anthropic_upstream() {
        let exec = Arc::new(CannedExec(vec![
            r#"{"id":"msg_1","type":"message","model":"claude","role":"assistant","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":2,"output_tokens":1}}"#,
        ]));
        let router = crate::app::app(routed_on_wire(exec, ar_registry::WireFormat::Anthropic));
        let resp = drive(
            &router,
            post_to(
                "/v1/chat/completions",
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let body = body_of(resp).await;
        assert_eq!(body["object"], "chat.completion", "{body}");
        assert_eq!(body["choices"][0]["message"]["content"], "hi", "{body}");
    }

    #[tokio::test]
    async fn openai_stream_should_carry_chat_chunks_for_an_anthropic_upstream() {
        let exec = Arc::new(CannedExec(vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"c\",\"usage\":{\"input_tokens\":2}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]));
        let router = crate::app::app(routed_on_wire(exec, ar_registry::WireFormat::Anthropic));
        let resp = drive(
            &router,
            post_to(
                "/v1/chat/completions",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("\"content\":\"hi\""), "{text}");
        assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
        assert!(!text.contains("message_start"), "{text}");
    }

    #[tokio::test]
    async fn openai_chat_should_answer_in_the_openai_shape_for_a_responses_upstream() {
        let exec = Arc::new(CannedExec(vec![
            r#"{"id":"resp_1","object":"response","model":"grok","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}"#,
        ]));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::OpenaiResponses,
        ));
        let resp = drive(
            &router,
            post_to(
                "/v1/chat/completions",
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let body = body_of(resp).await;
        assert_eq!(body["object"], "chat.completion", "{body}");
        assert_eq!(body["choices"][0]["message"]["content"], "hi", "{body}");
    }

    #[tokio::test]
    async fn openai_stream_should_carry_chat_chunks_for_a_responses_upstream() {
        let exec = Arc::new(CannedExec(vec![
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"grok\"}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n",
        ]));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::OpenaiResponses,
        ));
        let resp = drive(
            &router,
            post_to(
                "/v1/chat/completions",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("\"content\":\"hi\""), "{text}");
        assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
        assert!(!text.contains("response.created"), "{text}");
    }

    #[tokio::test]
    async fn openai_stream_should_carry_chat_chunks_for_a_gemini_upstream() {
        let exec = Arc::new(CannedExec(vec![
            "data: {\"responseId\":\"g1\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"!\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":2,\"totalTokenCount\":4}}\r\n\r\n",
        ]));
        let router = crate::app::app(routed_on_wire(exec, ar_registry::WireFormat::Gemini));
        let resp = drive(
            &router,
            post_to(
                "/v1/chat/completions",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("\"content\":\"hi\""), "{text}");
        assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
        assert!(!text.contains("candidates"), "{text}");
    }

    /// One OpenAI completion, as a non-stream upstream answers it.
    const OPENAI_COMPLETION: &str = r#"{"id":"c1","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#;

    #[tokio::test]
    async fn anthropic_messages_should_answer_in_the_messages_shape_for_an_openai_upstream() {
        // A system turn inside `messages` is the shape Claude Code sends, and it
        // is the request that used to be refused as an unknown role.
        let exec = Arc::new(CannedExec(vec![OPENAI_COMPLETION]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            post_to(
                "/v1/messages",
                r#"{"model":"m","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let status = resp.status();
        let body = body_of(resp).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert_eq!(body["type"], "message", "{body}");
        assert_eq!(body["content"][0]["text"], "hi", "{body}");
    }

    /// A Responses client on a Responses upstream is the native pair: the reply is
    /// relayed as the upstream wrote it, not re-synthesised, so no field is lost.
    #[tokio::test]
    async fn responses_stream_should_relay_a_responses_upstream_unchanged() {
        let frames = [
            "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_1\",\"model\":\"grok\"}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"delta\":\"hi\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n",
        ];
        let exec = Arc::new(CannedExec(frames.to_vec()));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::OpenaiResponses,
        ));
        let resp = drive(
            &router,
            post_to(
                "/v1/responses",
                r#"{"model":"m","stream":true,"input":"hi"}"#,
            ),
        )
        .await;

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert_eq!(text, frames.concat(), "{text}");
    }

    #[tokio::test]
    async fn responses_should_answer_in_the_responses_shape_for_an_openai_upstream() {
        let exec = Arc::new(CannedExec(vec![OPENAI_COMPLETION]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            post_to("/v1/responses", r#"{"model":"m","input":"hi"}"#),
        )
        .await;

        let body = body_of(resp).await;
        assert_eq!(body["object"], "response", "{body}");
        assert_eq!(body["output"][0]["content"][0]["text"], "hi", "{body}");
    }

    #[tokio::test]
    async fn ollama_chat_should_answer_in_the_ollama_shape_for_an_openai_upstream() {
        let exec = Arc::new(CannedExec(vec![OPENAI_COMPLETION]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            post_to(
                "/api/chat",
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let body = body_of(resp).await;
        assert_eq!(body["message"]["content"], "hi", "{body}");
        assert_eq!(body["done"], true, "{body}");
    }

    #[tokio::test]
    async fn anthropic_stream_should_end_with_message_stop_and_no_openai_frames() {
        let exec = Arc::new(CannedExec(vec![
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            post_to(
                "/v1/messages",
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
        )
        .await;

        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("event: message_start"), "{text}");
        assert!(text.contains("event: message_stop"), "{text}");
        assert!(!text.contains("chat.completion.chunk"), "{text}");
    }

    #[tokio::test]
    async fn an_ollama_non_stream_reply_counts_its_root_fields() {
        // The wave D bug this wave found while building it: the server passed
        // Ollama's reply root to a normalizer that could not read it, so every
        // non-streaming Ollama reply counted as zero in headers and ledger.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let reply = "{\"model\":\"m\",\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"prompt_eval_count\":9,\"eval_count\":4,\"done\":true}";
        let exec = Arc::new(CannedExec(vec![reply]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            post_to(
                "/api/chat",
                "{\"model\":\"m\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}",
            ),
        )
        .await;
        assert_eq!(
            resp.headers()
                .get(TOKENS_IN_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("9"),
            "the prompt count rides the header"
        );
        assert_eq!(
            resp.headers()
                .get(TOKENS_OUT_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("4"),
        );
        drain_body(resp).await;
        let row = only_row(&ledger).expect("the reply was recorded");
        assert_eq!(row.total_tokens, 13);
    }

    #[test]
    fn the_scanner_reads_each_dialects_usage_shape() {
        // The ledger row stores only the sum, so the split is pinned here, at
        // the scanner, where prompt and completion are still separate numbers.
        let usage = |value: serde_json::Value| ar_tokens::NormalizedUsage::from_usage(&value);
        let scan = |dialect: Dialect, chunks: &[&[u8]]| {
            let mut scanner = UsageScanner::new(dialect);
            for chunk in chunks {
                scanner.feed(chunk);
            }
            scanner.finish();
            scanner.usage()
        };

        // OpenAI: usage rides in the data frame that carries one.
        let got = scan(
            Dialect::OpenAi,
            &[
                b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n",
                b"data: [DONE]\n\n",
            ],
        )
        .expect("openai usage frame");
        assert_eq!(usage(got), ar_tokens::NormalizedUsage::new(11, 7));

        // Anthropic: input in the first frame, output in the last.
        let got = scan(
            Dialect::Anthropic,
            &[
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21}}}\n\n",
                b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":5}}\n\n",
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
            ],
        )
        .expect("anthropic compose");
        assert_eq!(usage(got), ar_tokens::NormalizedUsage::new(21, 5));

        // Responses: the completed event carries the response object with
        // its usage inside.
        let got = scan(
            Dialect::Responses,
            &[b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"],
        )
        .expect("responses completed");
        assert_eq!(usage(got), ar_tokens::NormalizedUsage::new(3, 2));

        // Responses: the incomplete event is the other terminal one, and its
        // usage is the same shape.
        let got = scan(
            Dialect::Responses,
            &[b"data: {\"type\":\"response.incomplete\",\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"],
        )
        .expect("responses incomplete");
        assert_eq!(usage(got), ar_tokens::NormalizedUsage::new(3, 2));

        // Ollama: the final `done:true` NDJSON line carries both counts at
        // its root.
        let got = scan(
            Dialect::Ollama,
            &[b"{\"model\":\"m\",\"done\":true,\"prompt_eval_count\":9,\"eval_count\":4}\n"],
        )
        .expect("ollama final line");
        assert_eq!(usage(got), ar_tokens::NormalizedUsage::new(9, 4));
    }

    #[test]
    fn the_scanner_composes_an_anthropic_usage_from_frames_far_apart() {
        // Anthropic splits its counts: the input rides in the opening
        // `message_start` and the output in a later `message_delta`, with the
        // whole answer's worth of content frames between them. The old shape
        // kept a first frame and a two-frame tail, so the input was only
        // found when the start frame happened to be the first chunk and the
        // output only when the delta happened to be in the last two. The
        // scanner holds the first start frame and the last delta however far
        // apart they are, and composes them.
        let mut scanner = UsageScanner::new(Dialect::Anthropic);
        scanner.feed(
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"cache_read_input_tokens\":3}}}\n\n",
        );
        // Content frames, enough of them that a two-frame window would have
        // forgotten the opening frame long before the delta arrived.
        for index in 0..50 {
            scanner.feed(
                format!(
                    "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":{index},\"delta\":{{\"type\":\"text_delta\",\"text\":\"hi\"}}}}\n\n"
                )
                .as_bytes(),
            );
        }
        scanner.feed(
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":5}}\n\n",
        );
        scanner.feed(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
        scanner.finish();

        let got = scanner.usage().expect("the composed anthropic usage");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(24, 5),
            "the input count and the output count are composed into one figure"
        );
    }

    #[test]
    fn the_scanner_stays_silent_when_no_usage_was_seen() {
        // Every dialect's "no counts arrived" answer is the same: nothing,
        // so the tee records nothing rather than a zero row that would read
        // as a free request.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
        scanner.feed(b"data: [DONE]\n\n");
        scanner.finish();

        assert!(scanner.usage().is_none());
    }

    #[test]
    fn a_partial_line_yields_no_usage_until_it_is_complete() {
        // A half-arrived usage frame is not a usage frame: the scanner is
        // still holding the line's bytes, so there is nothing to report yet.
        // Reporting the partial line's prefix as usage would invent a count
        // the upstream never sent, which is exactly what the ledger must not
        // hold.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(b"data: {\"usage\":{\"prompt_tokens\":11,\"completion_tok");
        assert!(
            scanner.usage().is_none(),
            "a partial line was reported as a usage frame"
        );

        // The rest of the line arrives: now it is a frame.
        scanner.feed(b"ens\":7}}\n\n");
        scanner.finish();
        let got = scanner.usage().expect("the completed usage frame");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    #[test]
    fn a_partial_line_that_never_completes_yields_no_usage() {
        // A stream cut before its usage frame's line ended carries no count
        // the upstream actually sent: the honest answer is none, not the
        // prefix of a frame that never arrived whole.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(b"data: {\"usage\":{\"prompt_tokens\":11,\"completion_tok");
        scanner.finish();

        assert!(
            scanner.usage().is_none(),
            "a truncated line was reported as a usage frame"
        );
    }

    #[test]
    fn the_scanner_reads_a_frame_split_across_chunks() {
        // `reqwest` yields at network-chunk boundaries, which are not SSE-event
        // boundaries, so the usage frame can straddle two chunks. A scanner
        // that only looked at whole chunks would miss it and the ledger would
        // record nothing.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,");
        scanner.feed(b"\"completion_tokens\":7}}\n\n");
        scanner.feed(b"data: [DONE]\n\n");
        scanner.finish();

        let got = scanner.usage().expect("the split usage frame");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    #[test]
    fn the_scanner_keeps_a_usage_frame_that_a_keepalive_tail_would_have_evicted() {
        // The old shape kept a window of the last two frames. An upstream that
        // sends its usage and then a long tail of keepalives evicted the usage
        // before the stream ended, and the ledger recorded nothing. Scanning
        // each line as it arrives cannot evict anything.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n",
        );
        for _ in 0..20 {
            scanner.feed(b"data: {\"choices\":[]}\n\n");
        }
        scanner.feed(b"data: [DONE]\n\n");
        scanner.finish();

        let got = scanner.usage().expect("the usage frame survived the tail");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    #[test]
    fn the_scanner_reads_a_usage_frame_behind_a_variant_data_prefix() {
        // The SSE grammar writes `data: ` with one space, but implementations
        // ship `data:` with no space and with several, and a usage frame behind
        // a variant spelling is still a usage frame.
        for prefix in [&b"data: "[..], b"data:", b"data:   ", b"Data: "] {
            let mut scanner = UsageScanner::new(Dialect::OpenAi);
            let line = [
                prefix,
                b"{\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n",
            ]
            .concat();
            scanner.feed(&line);
            scanner.finish();

            let got = scanner
                .usage()
                .unwrap_or_else(|| panic!("no usage behind the prefix {prefix:?}"));
            assert_eq!(
                ar_tokens::NormalizedUsage::from_usage(&got),
                ar_tokens::NormalizedUsage::new(11, 7),
                "the prefix {prefix:?} lost the usage frame"
            );
        }
    }

    #[test]
    fn the_scanner_reads_a_trailing_line_that_ends_without_a_newline() {
        // A stream may end without a final newline. Such a line is complete in
        // every other sense, and dropping it would lose a usage frame the
        // upstream did send.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(b"data: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}");
        // The tee calls `finish` on the terminal poll, before it reads the
        // usage. The test mirrors that order.
        scanner.finish();

        let got = scanner.usage().expect("the trailing usage frame");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    #[test]
    fn the_scanner_resynchronises_after_an_oversized_line() {
        // An upstream that sends an endless line must not be able to grow the
        // scanner's buffer, and it must not be able to hide the usage frame
        // that comes after it: the scanner drops the oversized line whole and
        // resumes on the next one.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(&vec![b'x'; USAGE_FRAME_CAP + 1]);
        scanner.feed(b"\ndata: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n");
        scanner.finish();

        let got = scanner
            .usage()
            .expect("the usage frame after the oversized line");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    /// Polls a stream to its terminal `None`, which is when `UsageTee` records.
    ///
    /// The tee does its accounting on the last poll, so a test that reads the
    /// metrics has to drive it there rather than stopping after the first frame.
    #[cfg(test)]
    fn block_on_stream<S: futures::Stream<Item = Bytes> + Unpin>(stream: &mut S) -> Vec<Bytes> {
        use std::task::Context;

        let mut out = Vec::new();
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        loop {
            match std::pin::Pin::new(&mut *stream).poll_next(&mut cx) {
                std::task::Poll::Ready(Some(chunk)) => out.push(chunk),
                std::task::Poll::Ready(None) => return out,
                std::task::Poll::Pending => panic!("stream stalled in a test"),
            }
        }
    }

    #[tokio::test]
    async fn a_served_request_reaches_the_trace_and_the_audit_ledger() {
        // The write path's whole claim: `ar-obs`'s trace and audit halves are no
        // longer library-only. Both are armed by `Components::obs_dir`, and one
        // served request must leave a trace line naming its provider AND a
        // bounded audit row — the split, where the row is the same width on disk
        // whatever the provider answered.
        let dir = std::env::temp_dir().join(format!("ar-obs-rs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exec = Arc::new(CannedExec(vec![
            r#"{"id":"r1","usage":{"prompt_tokens":11,"completion_tokens":7}}"#,
        ]));
        let state = Components {
            exec,
            ledger: Some(Arc::new(Mutex::new(
                ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
            ))),
            obs_dir: Some(dir.clone()),
            ..Components::unconfigured(one_provider_config())
        }
        .into_state();
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // Dropped before reading: `AuditLedger` takes redb's exclusive file
        // lock, so the writer and any reader cannot coexist in one process. That
        // is redb's contract rather than a choice here, and it is the same
        // property that makes two proxies sharing one obs dir impossible.
        drop(router);

        let audit = ar_obs::AuditLedger::open(&dir.join("audit.redb")).expect("audit open");
        let rows = audit.query(0, u64::MAX).expect("audit query");
        assert_eq!(rows.len(), 1, "one served request, one row: {rows:?}");
        assert!(
            rows[0].contains("admit ok routed"),
            "the row is the bounded tuple, not the trace line: {rows:?}"
        );
        drop(audit);

        // Any `ar-trace-<day>.jsonl` in the directory: the day index moves with
        // the wall clock, so pinning `0` would make this test pass for a few
        // hours every day and fail for the rest.
        let trace_file = std::fs::read_dir(&dir)
            .expect("trace dir")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("ar-trace-"))
            })
            .expect("a trace file was written");
        let trace = std::fs::read_to_string(&trace_file).expect("trace body");
        assert!(
            trace.contains(r#""tokens_in":11"#) && trace.contains(r#""tokens_out":7"#),
            "the trace line carries the full figure: {trace}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_streamed_reply_reaches_the_routing_metrics() {
        // The tee used to be armed only when a ledger was configured, so a
        // streamed request reached neither the ledger nor `metrics.work` and
        // `ar_requests_total` silently under-counted every stream. Pin the half
        // that was missing: with no ledger at all, the observation still lands.
        let state = routed_with_ledger(
            Arc::new(CannedExec(vec![])),
            Arc::new(Mutex::new(
                ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
            )),
        );
        let mut tee = UsageTee {
            inner: Box::pin(futures::stream::iter([
                // The first chunk is a content frame; OpenAI usage rides in a
                // later frame, and the scanner reads each line as it arrives,
                // so the usage in the second chunk is seen.
                Bytes::from_static(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"),
                Bytes::from_static(
                    b"data: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3}}\n\n",
                ),
            ])),
            scanner: UsageScanner::new(Dialect::OpenAi),
            state,
            key_id: "anonymous".to_owned(),
            session: Some("sess-x".to_owned()),
            serving: ServingAttribution::new(
                &ProviderId::new("soak-stub"),
                &Strng::from("m"),
                2,
                crate::telemetry::ChainObservation::default(),
            ),
            generation: 0,
            combo: "combo-under-test".to_owned(),
            dispatched: Instant::now(),
            first_byte: None,
        };
        // Drain to the terminal poll, which is when `record` runs.
        block_on_stream(&mut tee);

        let rendered = tee.state.metrics.work.render();
        assert!(
            rendered.contains(r#"ar_requests_total{provider="soak-stub""#),
            "a streamed reply must be observed; got:\n{rendered}"
        );
        assert!(
            rendered.contains(
                r#"ar_tokens_in_total{provider="soak-stub",family="unpriced",decision="primary"} 7"#
            ),
            "streamed input tokens must be counted; got:\n{rendered}"
        );
        assert!(
            rendered.contains(r#"ar_tokens_out_total{provider="soak-stub",family="unpriced",decision="primary"} 3"#),
            "streamed output tokens must be counted; got:\n{rendered}"
        );
    }

    #[tokio::test]
    async fn a_streamed_reply_is_observed_once() {
        // One served request is one trace line and one audit row, whichever arm
        // served it. The streaming arm's observation is written from two
        // places that each call the writer, so a stream could leave three rows
        // for one request: the audit ledger would report the same reply
        // three times, and the trace file would carry it three times too.
        let dir = std::env::temp_dir().join(format!("ar-obs-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exec = Arc::new(CannedExec(vec![
            r#"data: {"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7}}"#,
        ]));
        let state = Components {
            exec,
            obs_dir: Some(dir.clone()),
            ..Components::unconfigured(one_provider_config())
        }
        .into_state();
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        drain_body(resp).await;

        // Dropped before reading: `AuditLedger` takes redb's exclusive file
        // lock, so the writer and any reader cannot coexist in one process.
        drop(router);

        let audit = ar_obs::AuditLedger::open(&dir.join("audit.redb")).expect("audit open");
        let rows = audit.query(0, u64::MAX).expect("audit query");
        assert_eq!(rows.len(), 1, "one streamed request, one row: {rows:?}");
        drop(audit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_line_over_the_cap_is_not_kept_for_accounting() {
        // The cap is what keeps the scanner's buffer bounded against an
        // upstream that ships an endless line: a line that big is payload, not
        // bookkeeping, and the scanner must drop it rather than hold it.
        let huge = vec![b'x'; USAGE_FRAME_CAP + 1];
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(&huge);

        assert!(
            scanner.pending.is_empty(),
            "an over-cap line was held in the buffer"
        );
        assert!(scanner.usage().is_none());
    }

    #[test]
    fn an_over_cap_line_does_not_swallow_the_line_that_follows_it() {
        // The cap drops the oversized line, but the drop must end at that
        // line's own newline: the usage frame that comes after it is still a
        // usage frame. A scanner that resumed one line late would drop the
        // usage with the oversized line, and a stream whose payload happens to
        // exceed the cap would record nothing.
        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(&vec![b'x'; USAGE_FRAME_CAP + 1]);
        scanner.feed(b"\n");
        scanner.feed(b"data: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n");
        scanner.finish();

        let got = scanner
            .usage()
            .expect("the usage frame after the oversized line");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    #[test]
    fn an_over_cap_line_and_the_line_after_it_can_share_one_chunk() {
        // The same drop, arriving in one chunk: the oversized line's own
        // newline ends the oversized line, so the usage frame on the next
        // line is still a usage frame. The drop must not run one line past
        // the newline that ended it.
        let mut chunk = vec![b'x'; USAGE_FRAME_CAP + 1];
        chunk.push(b'\n');
        chunk.extend_from_slice(
            b"data: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7}}\n\n",
        );

        let mut scanner = UsageScanner::new(Dialect::OpenAi);
        scanner.feed(&chunk);
        scanner.finish();

        let got = scanner
            .usage()
            .expect("the usage frame after the oversized line");
        assert_eq!(
            ar_tokens::NormalizedUsage::from_usage(&got),
            ar_tokens::NormalizedUsage::new(11, 7)
        );
    }

    /// A panel of two that answers distinctly, and (optionally) a judge.
    ///
    /// The judge is provider `b`, which is also a panel member, so `b` is asked
    /// twice; the reply distinguishes panel from judge by request body, which is
    /// also how the judge test proves the panel texts reached it.
    struct ScriptedPanelJudge {
        refuse_judge: bool,
        seen: Mutex<Vec<String>>,
    }

    impl ScriptedPanelJudge {
        fn ok() -> Self {
            Self {
                refuse_judge: false,
                seen: Mutex::new(Vec::new()),
            }
        }

        fn refusing() -> Self {
            Self {
                refuse_judge: true,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl ArExec for ScriptedPanelJudge {
        fn post_chat<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let body = String::from_utf8_lossy(&canonical.body).into_owned();
            // The judge directive is the only body that names sources, so it is
            // how a panel request and a judge request are told apart.
            let is_judge = body.contains("model-fusion panel");
            self.seen.lock().expect("recorder").push(body);
            let text = if is_judge {
                if self.refuse_judge {
                    "refused".to_owned()
                } else {
                    "synthesized answer".to_owned()
                }
            } else if provider.as_str() == "a" {
                "from a".to_owned()
            } else {
                "from b".to_owned()
            };
            let refused = is_judge && self.refuse_judge;
            let payload = format!("{{\"choices\":[{{\"message\":{{\"content\":\"{text}\"}}}}]}}");
            Box::pin(async move {
                if refused {
                    Ok(Upstream::failure(
                        StatusCode::SERVICE_UNAVAILABLE,
                        Bytes::from_static(b"judge refused"),
                        None,
                    ))
                } else {
                    Ok(Upstream::success(Box::pin(futures::stream::iter([
                        Bytes::from(payload),
                    ]))))
                }
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move { Err(ExecError::Transport("no media here".to_owned())) })
        }
    }

    #[tokio::test]
    async fn a_fusion_panel_without_a_judge_answers_with_the_first_2xx() {
        // The reference's default: no judge configured means the panel's first
        // 2xx IS the answer. A judge must never be invented.
        let exec = Arc::new(ScriptedPanelJudge::ok());
        let router = crate::app::app(routed_fusion(exec, None));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(PROVIDER_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("a")
        );
        let body = body_of(resp).await;
        assert_eq!(body["choices"][0]["message"]["content"], "from a");
    }

    #[tokio::test]
    async fn a_fusion_judge_replaces_the_panel_answer_with_its_own() {
        // With a judge named, the synthesis IS the response and the judge is the
        // provider that served it — the panel answers are its input, not the
        // client's answer.
        let exec = Arc::new(ScriptedPanelJudge::ok());
        let router = crate::app::app(routed_fusion(exec, Some("b/m")));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"which?"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(PROVIDER_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("b")
        );
        let body = body_of(resp).await;
        assert_eq!(
            body["choices"][0]["message"]["content"],
            "synthesized answer"
        );
    }

    #[tokio::test]
    async fn a_fusion_judge_failure_degrades_to_the_panel_answer() {
        // A refused judge must not throw away a completed fan-out: the panel's
        // first 2xx is still a usable answer.
        let exec = Arc::new(ScriptedPanelJudge::refusing());
        let router = crate::app::app(routed_fusion(exec, Some("b/m")));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(PROVIDER_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("a")
        );
        let body = body_of(resp).await;
        assert_eq!(body["choices"][0]["message"]["content"], "from a");
    }

    #[tokio::test]
    async fn a_fusion_panel_from_a_streaming_client_still_has_answers() {
        // The failure this pins: the fan-out buffers each member's answer to read
        // its text, and an SSE body is frames, not one answer — so a streaming
        // client asked with the fan-out passing its `stream: true` through would
        // yield a panel of empty texts and a judge synthesizing prose from
        // nothing. Every panel member must be asked non-streaming, whatever the
        // client asked for (the reference's `panelBody`, `stream: false`).
        let seen = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(StreamingAwarePanel {
            seen: Arc::clone(&seen),
        });
        let router = crate::app::app(routed_fusion(exec, Some("b/m")));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let requests = seen.lock().expect("recorder").clone();
        let panel_calls = requests
            .iter()
            .filter(|b| !b.contains("model-fusion panel"))
            .count();
        assert_eq!(panel_calls, 2, "both members were asked");
        assert!(
            requests
                .iter()
                .filter(|b| !b.contains("model-fusion panel"))
                .all(|b| !b.contains("\"stream\":true")),
            "a panel member must not be asked for a stream: {requests:?}"
        );
        // The judge's own ask is deliberately non-streaming too, and deliberately
        // asserted rather than left incidental: a fusion answer is one complete
        // answer, and relaying the judge's token stream would hand the client a
        // stream in place of the fusion it requested.
        let judge_bodies: Vec<&String> = requests
            .iter()
            .filter(|b| b.contains("model-fusion panel"))
            .collect();
        assert_eq!(judge_bodies.len(), 1, "one judge dispatch");
        assert!(
            judge_bodies[0].contains("\"stream\":false"),
            "the judge is asked non-streaming: {:?}",
            judge_bodies[0]
        );
    }

    /// A panel that refuses to answer as a stream: an SSE body instead of a
    /// completion, which is what a member would send if the fan-out passed the
    /// client's `stream: true` through.
    struct StreamingAwarePanel {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl ArExec for StreamingAwarePanel {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let body = String::from_utf8_lossy(&canonical.body).into_owned();
            let streaming = canonical.stream;
            let is_judge = body.contains("model-fusion panel");
            self.seen.lock().expect("recorder").push(body);
            Box::pin(async move {
                if streaming {
                    // The frame shape a real streamed member sends: no
                    // `choices[].message.content`, so an extractor reading it
                    // finds nothing.
                    let frame = concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"text\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    Ok(Upstream::success(Box::pin(futures::stream::iter([
                        Bytes::from(frame),
                    ]))))
                } else {
                    let text = if is_judge {
                        "synthesized answer"
                    } else {
                        "a complete answer"
                    };
                    let payload =
                        format!("{{\"choices\":[{{\"message\":{{\"content\":\"{text}\"}}}}]}}");
                    Ok(Upstream::success(Box::pin(futures::stream::iter([
                        Bytes::from(payload),
                    ]))))
                }
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move { Err(ExecError::Transport("no media here".to_owned())) })
        }
    }

    #[tokio::test]
    async fn a_fusion_panel_whose_members_all_refuse_answers_502() {
        let exec = Arc::new(FailingExec(429, "slow down"));
        let router = crate::app::app(routed_fusion(exec, None));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "panel_unavailable");
    }

    /// An upstream that never sends a byte, for the idle-path tests.
    fn stalled() -> ar_route::ChunkStream {
        Box::pin(futures::stream::pending())
    }

    /// Two keepalive frames out of an upstream that never answers.
    ///
    /// A real short interval rather than a paused clock: the property under test
    /// is that an idle upstream produces the *dialect's* frame, and a real timer
    /// is what actually exercises the `timeout` branch. 20ms x 2 is well under any
    /// test timeout and needs no `test-util` feature.
    async fn idle_frames(keepalive: Keepalive) -> Vec<String> {
        use futures::StreamExt;
        keepalive
            .relay(stalled(), "p", "m")
            .take(2)
            .map(|item| {
                String::from_utf8(item.expect("infallible").to_vec()).expect("frames are UTF-8")
            })
            .collect()
            .await
    }

    #[tokio::test]
    async fn an_idle_openai_stream_emits_a_decodable_keepalive() {
        // The hang this guards: a client that resets its first-token watchdog on
        // decoded frames gets nothing at all from a comment, so a long thinking
        // phase looks like a dead socket. OpenAI is the arm that every
        // OpenAI-compatible client lands on, and it had no idle test at all.
        let frames = idle_frames(Keepalive::new(Dialect::OpenAi, Duration::from_millis(20))).await;
        assert_eq!(
            frames.len(),
            2,
            "an idle stream was not kept alive: {frames:?}"
        );
        for frame in &frames {
            assert!(
                frame.starts_with("data: "),
                "an idle OpenAI stream needs a decodable frame, not a comment: {frame}"
            );
        }
    }

    #[tokio::test]
    async fn an_idle_stream_emits_the_dialects_own_keepalive() {
        let keepalive = Keepalive::new(Dialect::Anthropic, Duration::from_millis(20));
        assert!(!keepalive.is_noop());
        let frames = idle_frames(keepalive).await;
        assert_eq!(
            frames.len(),
            2,
            "an idle stream was not kept alive: {frames:?}"
        );
        for frame in &frames {
            assert!(
                frame.contains("event: ping"),
                "not an Anthropic ping: {frame}"
            );
        }
    }

    #[tokio::test]
    async fn an_idle_responses_stream_emits_in_progress_frames() {
        let frames = idle_frames(Keepalive::new(
            Dialect::Responses,
            Duration::from_millis(20),
        ))
        .await;
        assert_eq!(
            frames.len(),
            2,
            "an idle stream was not kept alive: {frames:?}"
        );
        for frame in &frames {
            assert!(
                frame.contains("response.in_progress"),
                "not an in-progress frame: {frame}"
            );
        }
    }

    #[tokio::test]
    async fn a_healthy_stream_is_relayed_untouched() {
        // A keepalive nobody needed is a frame a strict client has to tolerate
        // for nothing, so one must not appear when the upstream is already
        // producing bytes faster than the interval.
        let frames = drain(
            Keepalive::new(Dialect::OpenAi, NOWAIT),
            vec![
                Bytes::from_static(b"data: {\"delta\":{\"content\":\"He\"}}\n\n"),
                Bytes::from_static(b"data: {\"delta\":{\"content\":\"llo\"}}\n\n"),
                Bytes::from_static(b"data: [DONE]\n\n"),
            ],
        )
        .await;
        assert_eq!(frames.len(), 3, "a fast stream gained a frame: {frames:?}");
        assert!(
            !frames.iter().any(|f| f.contains("keepalive")),
            "keepalive on a fast stream: {frames:?}"
        );
    }

    #[tokio::test]
    async fn ollama_is_relayed_verbatim() {
        // NDJSON: any frame this relay invented would be a line the client
        // cannot parse, and a truncated-NDJSON signal is not worth that.
        let keepalive = Keepalive::new(Dialect::Ollama, NOWAIT);
        assert!(keepalive.is_noop());
        // NDJSON, and the relay adds nothing: the frame is the upstream's own
        // bytes, trailing newline included.
        let frames = drain(keepalive, vec![Bytes::from_static(b"{\"done\":false}\n")]).await;
        assert_eq!(frames, ["{\"done\":false}\n"]);
    }

    #[tokio::test]
    async fn an_anthropic_truncated_stream_gets_its_own_error_event() {
        // The per-dialect half of the truncation signal, end to end: a bare
        // `data:` line here would be dropped by the client whose watchdog the
        // keepalive exists for.
        let frames = drain(
            Keepalive::new(Dialect::Anthropic, NOWAIT),
            vec![Bytes::from_static(
                b"event: content_block_delta\ndata: {}\n\n",
            )],
        )
        .await;
        assert_eq!(frames.len(), 2, "{frames:?}");
        assert!(
            frames[1].starts_with("event: error"),
            "not an Anthropic error event: {frames:?}"
        );
    }

    #[tokio::test]
    async fn a_responses_stream_terminated_by_completed_gets_no_error_frame() {
        let frames = drain(
            Keepalive::new(Dialect::Responses, NOWAIT),
            vec![
                Bytes::from_static(b"data: {\"type\":\"response.output_text.delta\"}\n\n"),
                Bytes::from_static(b"data: {\"type\":\"response.completed\"}\n\n"),
            ],
        )
        .await;
        assert_eq!(
            frames.len(),
            2,
            "a terminated Responses stream gained a frame: {frames:?}"
        );
    }

    #[tokio::test]
    async fn an_empty_stream_gets_the_truncation_frame() {
        // An upstream that produced nothing and then closed is a failed answer,
        // and a client that got zero bytes is waiting on a frame that will not
        // come. Named in-band, the same as a cut mid-stream (R3). Before the fix
        // the check was `== Some(false)`, which left this case silent.
        let frames = drain(Keepalive::new(Dialect::OpenAi, NOWAIT), vec![]).await;
        assert_eq!(
            frames.len(),
            1,
            "an empty stream was not named in-band: {frames:?}"
        );
    }

    // --- the 415 guard, through the router ----------------------------

    #[tokio::test]
    async fn a_text_plain_body_is_a_415_and_never_reaches_the_translator() {
        // Letting it through produces a 400 about JSON syntax, which sends an
        // operator to the wrong place entirely.
        let router = crate::app::app(routed());
        let mut req = chat("hello", &[]);
        req.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        let resp = drive(&router, req).await;
        assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "unsupported_media_type");
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }

    /// A one-provider server whose `limits:` block is `limits`, with the
    /// in-memory ledger the spend arms read.
    fn limited(limits: &str) -> AppState {
        let mut config = one_provider_config();
        config.limits = ar_config::Config::parse(limits, |_| Ok(None))
            .expect("test limits parse")
            .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        Components {
            ledger: Some(ledger),
            ..Components::unconfigured(config)
        }
        .into_state()
    }

    #[tokio::test]
    async fn a_key_past_its_requests_per_minute_is_told_when_to_retry() {
        let mut config = one_provider_config();
        config.limits = ar_config::Config::parse("limits:\n  default:\n    rpm: 1\n", |_| Ok(None))
            .expect("test limits parse")
            .limits;
        let router = crate::app::app(Components::unconfigured(config).into_state());
        let body = "{\"model\":\"m\",\"messages\":[]}";
        let first = drive(&router, chat(body, &[])).await;
        assert_ne!(
            first.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "the first request is within the bucket"
        );
        let second = drive(&router, chat(body, &[])).await;
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry = second
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        assert_eq!(
            retry,
            Some(61),
            "a full minute plus the rounding-up second, so a client that waits exactly it is admitted"
        );
    }

    #[tokio::test]
    async fn a_key_past_its_token_ceiling_is_refused_before_dispatch() {
        let router = crate::app::app(limited("limits:\n  default:\n    tokens: 1\n"));
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["type"], "billing_error");
        assert_eq!(body["error"]["code"], "payment_required");
        assert_eq!(body["error"]["reason"], "token_cap");
    }

    #[tokio::test]
    async fn a_key_past_its_dollar_ceiling_is_refused_before_dispatch() {
        let mut config = one_provider_config();
        // $1 per MTok both ways, so a request declaring fifty output tokens
        // projects past a one-micro-dollar ceiling whatever the input counts.
        config.prices.set(
            "p",
            "m",
            ar_tokens::Prices {
                input_micros_per_mtok: 1_000_000,
                output_micros_per_mtok: 1_000_000,
            },
        );
        config.limits =
            ar_config::Config::parse("limits:\n  default:\n    usd_micros: 1\n", |_| Ok(None))
                .expect("test limits parse")
                .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let router = crate::app::app(
            Components {
                ledger: Some(ledger),
                ..Components::unconfigured(config)
            }
            .into_state(),
        );
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(body_of(resp).await["error"]["reason"], "usd_cap");
    }

    #[tokio::test]
    async fn a_key_refusing_unpriced_models_gets_a_402_for_a_model_with_no_row() {
        // The one-provider catalog is a provider no registry row covers, so the
        // projection is unpriced and `refuse_unpriced` is the arm that bites.
        let router = crate::app::app(limited("limits:\n  default:\n    refuse_unpriced: true\n"));
        let resp = drive(&router, chat("{\"model\":\"m\",\"messages\":[]}", &[])).await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(body_of(resp).await["error"]["reason"], "unpriced");
    }

    #[tokio::test]
    async fn spend_arms_stay_inert_without_a_ledger() {
        // A cap that cannot read its spend is not a cap: the request passes to
        // the pipeline (and fails there, at the null executor, for unrelated
        // reasons) rather than at the policy layer.
        let mut config = one_provider_config();
        config.limits =
            ar_config::Config::parse("limits:\n  default:\n    tokens: 1\n", |_| Ok(None))
                .expect("test limits parse")
                .limits;
        let router = crate::app::app(Components::unconfigured(config).into_state());
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_ne!(
            resp.status(),
            StatusCode::PAYMENT_REQUIRED,
            "no ledger means the spend arms read nothing and deny nothing"
        );
    }

    #[tokio::test]
    async fn a_key_under_its_token_ceiling_reaches_the_pipeline() {
        // The mirror of the over-cap test: a ceiling the request stays well
        // under must not cost it anything at the policy layer, so the request
        // proceeds to dispatch and fails there, at the null executor, for
        // unrelated reasons.
        let router = crate::app::app(limited("limits:\n  default:\n    tokens: 100000\n"));
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_ne!(resp.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[tokio::test]
    async fn an_unpriced_model_serves_when_the_key_does_not_refuse_unpriced() {
        // The same provider with no pricing row, but the default posture: the
        // request prices at zero and serves rather than being denied —
        // refuse_unpriced is opt-in, and without it an unknown row is a cost
        // of zero, not a refusal.
        let router = crate::app::app(limited("limits:\n  default:\n    usd_micros: 1000\n"));
        let resp = drive(&router, chat("{\"model\":\"m\",\"messages\":[]}", &[])).await;
        assert_ne!(resp.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[tokio::test]
    async fn the_402_names_its_arm_in_a_header_and_never_its_amounts() {
        let router = crate::app::app(limited("limits:\n  default:\n    tokens: 1\n"));
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        let deny = resp
            .headers()
            .get(DENY_HEADER)
            .and_then(|v| v.to_str().ok());
        assert_eq!(deny, Some("token_cap"), "the arm, not the amounts");
    }

    // --- the per-target budget arm ----------------------------------------

    /// A two-target server: provider `p` serving model `m`, and provider `q`
    /// serving model `m2`, in one combo `m`.
    ///
    /// Two targets because the whole point of the arm is that a target with no
    /// budget left hands the request to a **sibling**, and one target cannot
    /// show a handover.
    fn two_target_config() -> ServerConfig {
        let mut config = ServerConfig::single(
            0,
            Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("p"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("q"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m2"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "m",
            Strategy::Priority,
            vec![
                ComboTarget::new(ProviderId::new("p"), "m"),
                ComboTarget::new(ProviderId::new("q"), "m2"),
            ],
        )];
        config
    }

    /// A two-target server whose `limits:` block is `limits`, with an
    /// in-memory ledger the spend arms read — and the ledger itself, so a
    /// test can seed spend before the request.
    fn limited_two_target(
        limits: &str,
        exec: Arc<dyn ArExec>,
    ) -> (AppState, Arc<Mutex<ar_tokens::Ledger>>) {
        let mut config = two_target_config();
        config.limits = ar_config::Config::parse(limits, |_| Ok(None))
            .expect("test limits parse")
            .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = Components {
            exec,
            ledger: Some(ledger.clone()),
            ..Components::unconfigured(config)
        }
        .into_state();
        (state, ledger)
    }

    /// A two-combo server, so a `model:` scope has two models to tell apart.
    ///
    /// `m` and `m2` are separate combos over separate targets, so a limits
    /// row scoped to `m` can be asked to refuse `m` and leave `m2` alone.
    fn scoped_two_combo(limits: &str, exec: Arc<dyn ArExec>) -> AppState {
        let mut config = two_target_config();
        config.combos = vec![
            crate::config::RouteCombo::new(
                "m",
                Strategy::Priority,
                vec![ComboTarget::new(ProviderId::new("p"), "m")],
            ),
            crate::config::RouteCombo::new(
                "m2",
                Strategy::Priority,
                vec![ComboTarget::new(ProviderId::new("q"), "m2")],
            ),
        ];
        config.limits = ar_config::Config::parse(limits, |_| Ok(None))
            .expect("test limits parse")
            .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        Components {
            exec,
            ledger: Some(ledger),
            ..Components::unconfigured(config)
        }
        .into_state()
    }

    /// Records what each dispatch was asked for, so a handover is observable.
    ///
    /// The list is shared with the test rather than owned by the executor: the
    /// executor lives inside the server's state, and the test needs to read
    /// what it saw.
    struct RecordingProviders {
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl RecordingProviders {
        fn new() -> (Arc<Self>, Arc<Mutex<Vec<String>>>) {
            let seen = Arc::new(Mutex::new(Vec::new()));
            (Arc::new(Self { seen: seen.clone() }), seen)
        }
    }

    impl ArExec for RecordingProviders {
        fn post_chat<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            self.seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("{}/{}", provider.as_str(), canonical.model));
            Box::pin(async move {
                Ok(Upstream::success(Box::pin(futures::stream::iter(vec![
                    Bytes::from_static(
                        br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
                    ),
                ]))))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    /// Seeds one target's spend, so a test can start from a key that has
    /// already spent against one model and not another.
    fn seed_spend(
        ledger: &Arc<Mutex<ar_tokens::Ledger>>,
        provider: &str,
        model: &str,
        tokens: u32,
    ) {
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(&ar_tokens::Entry {
                key_id: "anonymous",
                provider,
                model,
                combo: "m",
                usage: ar_tokens::NormalizedUsage::new(tokens, 0),
                cost: ar_tokens::Cost::UNPRICED,
                created_at: 1_700_000_000,
                duration_ms: 0,
                ttft_ms: 0,
            })
            .expect("seed the spend");
    }

    #[tokio::test]
    async fn a_fusion_panel_member_over_its_budget_is_not_dispatched_to() {
        // `fusion` does not walk a chain — it builds its own panel from the
        // combo — so the chain filter never reached it. A member over its own
        // budget would spend the operator's money for an answer nobody can
        // use, so the panel is filtered on the same split.
        let (exec, seen) = RecordingProviders::new();
        let mut config = fusion_config(None);
        config.limits = ar_config::Config::parse(
            "limits:\n  default:\n    model_tokens:\n      \"a/m\": 1\n",
            |_| Ok(None),
        )
        .expect("test limits parse")
        .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(&ar_tokens::Entry {
                key_id: "anonymous",
                provider: "a",
                model: "m",
                combo: "m",
                usage: ar_tokens::NormalizedUsage::new(100, 0),
                cost: ar_tokens::Cost::UNPRICED,
                created_at: 1_700_000_000,
                duration_ms: 0,
                ttft_ms: 0,
            })
            .expect("seed the spend");
        let router = crate::app::app(
            Components {
                exec,
                ledger: Some(ledger),
                ..Components::unconfigured(config)
            }
            .into_state(),
        );
        let resp = drive(
            &router,
            chat(
                "{\"model\":\"m\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}",
                &[],
            ),
        )
        .await;
        assert_ne!(
            resp.status(),
            StatusCode::PAYMENT_REQUIRED,
            "the other panel member still has budget"
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !seen.iter().any(|s| s.starts_with("a/")),
            "the over-budget panel member was dispatched to anyway: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_pipeline_stage_over_its_budget_is_not_dispatched_to() {
        // A pipeline stage is not a fallback — each one answers a different
        // question — so a stage over its budget would fail the whole chain
        // rather than hand over to the next one.
        let (exec, seen) = StagedExec::new();
        let mut config = pipeline_config();
        config.limits = ar_config::Config::parse(
            "limits:\n  default:\n    model_tokens:\n      \"a/m\": 1\n",
            |_| Ok(None),
        )
        .expect("test limits parse")
        .limits;
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(&ar_tokens::Entry {
                key_id: "anonymous",
                provider: "a",
                model: "m",
                combo: "m",
                usage: ar_tokens::NormalizedUsage::new(100, 0),
                cost: ar_tokens::Cost::UNPRICED,
                created_at: 1_700_000_000,
                duration_ms: 0,
                ttft_ms: 0,
            })
            .expect("seed the spend");
        let router = crate::app::app(
            Components {
                exec,
                ledger: Some(ledger),
                ..Components::unconfigured(config)
            }
            .into_state(),
        );
        let resp = drive(
            &router,
            chat(
                "{\"model\":\"m\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}",
                &[],
            ),
        )
        .await;
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !seen.iter().any(|(provider, _)| provider == "a"),
            "the over-budget stage was dispatched to anyway: {seen:?}"
        );
        let _ = resp;
    }

    #[tokio::test]
    async fn a_target_over_its_own_budget_hands_the_request_to_a_sibling() {
        // The point of the arm: one model spending its own budget must not take
        // the whole request down when a sibling in the same chain has budget
        // left. Before this, the 402 arm ran against the chain's FIRST target
        // only, so the request died instead of failing over.
        let (exec, seen) = RecordingProviders::new();
        let (state, ledger) = limited_two_target(
            "limits:\n  default:\n    model_tokens:\n      \"p/m\": 1\n",
            exec,
        );
        // The first target has spent its own budget; the second has spent
        // nothing. The key-wide arm is unarmed, so only the per-target arm can
        // refuse.
        seed_spend(&ledger, "p", "m", 10);
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_ne!(
            resp.status(),
            StatusCode::PAYMENT_REQUIRED,
            "the sibling still has budget, so the request is served"
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            seen.first().map(String::as_str),
            Some("q/m2"),
            "the over-budget target was dispatched to anyway: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_chain_with_no_budget_left_is_refused_and_names_the_models() {
        // The other half: when every target is over its own budget, the
        // request is refused — and the refusal names the models, because
        // "your key is out of money" is not what happened and would send an
        // operator to the wrong place.
        let (exec, seen) = RecordingProviders::new();
        let (state, ledger) = limited_two_target(
            "limits:\n  default:\n    model_tokens:\n      \"p/m\": 1\n      \"q/m2\": 1\n",
            exec,
        );
        seed_spend(&ledger, "p", "m", 10);
        seed_spend(&ledger, "q", "m2", 10);
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(
            resp.headers()
                .get(DENY_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("model_token_cap"),
            "the arm, not the amounts"
        );
        let body = body_of(resp).await;
        assert_eq!(body["error"]["reason"], "model_token_cap");
        let message = body["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("p/m"),
            "the message names the models: {message}"
        );
        assert!(
            message.contains("q/m2"),
            "the message names the models: {message}"
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            seen.is_empty(),
            "an over-budget chain dispatched anyway: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_target_with_no_budget_of_its_own_still_counts_against_the_key() {
        // The old behaviour, preserved: a target with no `model_tokens` entry
        // falls under the key-wide ceiling, counted over the whole key. The
        // per-target arm constrains only the targets it names.
        let router = crate::app::app(limited("limits:\n  default:\n    tokens: 1\n"));
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(body_of(resp).await["error"]["reason"], "token_cap");
    }

    #[tokio::test]
    async fn a_ceiling_scoped_to_one_model_refuses_only_that_model() {
        // The whole point of `model:`: a ceiling written for one combo must not
        // refuse every other combo the same key asks for. Before the scope was
        // applied at request time, the scoped row was read unscoped and the
        // ceiling below refused BOTH requests.
        let (exec, seen) = RecordingProviders::new();
        let router = crate::app::app(scoped_two_combo(
            "limits:\n  default:\n    tokens: 1\n    model: m\n",
            exec,
        ));

        // The scoped model: over its ceiling, so refused.
        let refused = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(
            refused.status(),
            StatusCode::PAYMENT_REQUIRED,
            "the scoped ceiling must still bite the model it names"
        );
        assert_eq!(body_of(refused).await["error"]["reason"], "token_cap");

        // A different model: the scoped ceiling does not apply, so it is
        // served.
        let served = drive(
            &router,
            chat("{\"model\":\"m2\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(
            served.status(),
            StatusCode::OK,
            "a ceiling scoped to `m` must not refuse `m2`: {}",
            body_of(served).await
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            seen.len(),
            1,
            "only the unscoped model was dispatched: {seen:?}"
        );
    }

    #[tokio::test]
    async fn a_scoped_row_with_a_per_target_ceiling_still_leaves_other_models_alone() {
        // The scope is a statement about the whole row: a row scoped to `m` is
        // the row that governs `m`, and `m2` is governed by the default row (or
        // by nothing). A per-target ceiling carried by the scoped row must not
        // reach across and refuse `m2` — that is the same defect C5 fixed for
        // the key-wide arm, one arm over.
        //
        // The per-target ceiling is given a target that `m2` routes to, so a
        // scope-blind per-target arm WOULD refuse `m2` here.
        let (exec, seen) = RecordingProviders::new();
        let state = scoped_two_combo(
            "limits:\n  default:\n    model: m\n    model_tokens:\n      \"q/m2\": 1\n",
            exec,
        );
        // Seed the spend that puts `q/m2` over its own ceiling.
        {
            let ledger = state.ledger.as_ref().expect("a ledger").clone();
            ledger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record(&ar_tokens::Entry {
                    key_id: "anonymous",
                    provider: "q",
                    model: "m2",
                    combo: "m2",
                    usage: ar_tokens::NormalizedUsage::new(100, 0),
                    cost: ar_tokens::Cost::UNPRICED,
                    created_at: 1_700_000_000,
                    duration_ms: 0,
                    ttft_ms: 0,
                })
                .expect("seed the spend");
        }
        let router = crate::app::app(state);

        let served = drive(
            &router,
            chat("{\"model\":\"m2\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(
            served.status(),
            StatusCode::OK,
            "a row scoped to `m` must not refuse `m2` through its per-target ceiling: {}",
            body_of(served).await
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(seen.len(), 1, "the unscoped model was dispatched: {seen:?}");
    }

    #[tokio::test]
    async fn a_key_over_its_own_ceiling_is_refused_even_for_a_target_with_its_own() {
        // The key-wide arm is an ADDITIONAL constraint, not a replacement: a
        // key whose total spend is past its ceiling is refused whatever the
        // target's own budget says.
        let (exec, seen) = RecordingProviders::new();
        let (state, ledger) = limited_two_target(
            "limits:\n  default:\n    tokens: 100\n    model_tokens:\n      \"p/m\": 1000000\n",
            exec,
        );
        // The key-wide ceiling is 100 and the request projects under it, so the
        // only thing that can deny it is the key's own total spend.
        seed_spend(&ledger, "p", "m", 100);
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(body_of(resp).await["error"]["reason"], "token_cap");
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(seen.is_empty(), "dispatched past the key ceiling: {seen:?}");
    }

    #[tokio::test]
    async fn a_window_keeps_spend_outside_it_from_counting() {
        // The arm that makes a ceiling recoverable. Without a window, a key
        // that has spent its budget is refused FOREVER — the ledger is
        // append-only, so the spend can never be un-spent and the only remedy
        // is editing the config by hand.
        //
        // With a window, the spend inside the window counts and the spend
        // outside it does not. This seeds a row two days old against a 24-hour
        // window: the row is outside the window, so the key is inside its
        // budget again and the request is served.
        let (exec, seen) = RecordingProviders::new();
        let (state, ledger) = limited_two_target(
            "limits:\n  default:\n    tokens: 100\n    spend_window: 24h\n",
            exec,
        );
        // Two days ago, well outside a 24-hour window. The ceiling is 100
        // tokens and the request projects well under that, so the only thing
        // that could deny it is the historical spend.
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(&ar_tokens::Entry {
                key_id: "anonymous",
                provider: "p",
                model: "m",
                combo: "m",
                usage: ar_tokens::NormalizedUsage::new(100, 0),
                cost: ar_tokens::Cost::UNPRICED,
                created_at: epoch_now() - 2 * 86_400,
                duration_ms: 0,
                ttft_ms: 0,
            })
            .expect("seed the spend");
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_ne!(
            resp.status(),
            StatusCode::PAYMENT_REQUIRED,
            "spend outside the window does not count against it"
        );
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(seen.first().map(String::as_str), Some("p/m"));
    }

    #[tokio::test]
    async fn a_window_counts_spend_inside_it() {
        // The other half of the window: a row inside the window still counts,
        // so the window is a window and not a switch that disables the ceiling.
        let (exec, seen) = RecordingProviders::new();
        let (state, ledger) = limited_two_target(
            "limits:\n  default:\n    tokens: 100\n    spend_window: 24h\n",
            exec,
        );
        // A minute ago: inside the window, so this spend counts against it.
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(&ar_tokens::Entry {
                key_id: "anonymous",
                provider: "p",
                model: "m",
                combo: "m",
                usage: ar_tokens::NormalizedUsage::new(100, 0),
                cost: ar_tokens::Cost::UNPRICED,
                created_at: epoch_now() - 60,
                duration_ms: 0,
                ttft_ms: 0,
            })
            .expect("seed the spend");
        let router = crate::app::app(state);
        let resp = drive(
            &router,
            chat("{\"model\":\"m\",\"messages\":[],\"max_tokens\":50}", &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(body_of(resp).await["error"]["reason"], "token_cap");
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(seen.is_empty(), "dispatched past the ceiling: {seen:?}");
    }

    #[test]
    fn stamps_the_model_provider_and_version_the_response_carries() {
        let headers = headers_for(ar_tokens::ResponseMeta::default(), 1);
        assert_eq!(
            headers.get(MODEL_HEADER).and_then(|v| v.to_str().ok()),
            Some("m"),
            "the client's own model spelling is the one it can recognize"
        );
        assert_eq!(
            headers.get(PROVIDER_HEADER).and_then(|v| v.to_str().ok()),
            Some("openai"),
            "a succeeded outcome names the provider that answered"
        );
        assert_eq!(
            headers.get(VERSION_HEADER).and_then(|v| v.to_str().ok()),
            Some(super::SERVER_VERSION),
            "the version header and the crate must move together"
        );
    }

    #[tokio::test]
    async fn a_stream_response_carries_the_model_and_version_headers() {
        // The streamed arm shares the builder, so the cheap meta headers ride
        // the first flush rather than appearing only on buffered replies.
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(
            resp.headers().get(axum::http::header::CONTENT_TYPE),
            Some(&axum::http::HeaderValue::from_static("text/event-stream")),
            "the fixture must actually stream for the arm to be the streamed one"
        );
        assert!(
            resp.headers().contains_key(MODEL_HEADER),
            "no model header on a streamed response"
        );
        assert!(
            resp.headers().contains_key(VERSION_HEADER),
            "no version header on a streamed response"
        );
    }

    #[tokio::test]
    async fn a_non_stream_answer_is_counted_in_the_headers_and_the_ledger() {
        // Wave D's whole chain in one drive: buffer, read the upstream's own
        // `usage`, answer with the counted figures, and persist the same row.
        // The anonymous key id is the accounting name for a request no gate
        // verified — the config in this fixture arms no gate.
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let reply = r#"{"id":"r1","usage":{"prompt_tokens":11,"completion_tokens":7}}"#;
        let exec = Arc::new(CannedExec(vec![reply]));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;

        assert_eq!(
            resp.headers()
                .get(TOKENS_IN_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("11"),
            "the prompt count rides the header"
        );
        assert_eq!(
            resp.headers()
                .get(TOKENS_OUT_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("7"),
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body reads");
        assert_eq!(
            bytes.as_ref(),
            reply.as_bytes(),
            "the buffered relay is the upstream's own bytes"
        );
        let report = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(10)
            .expect("report");
        assert_eq!(
            report.rows.len(),
            1,
            "exactly one row: {rows:?}",
            rows = report.rows
        );
        assert_eq!(report.rows[0].key_id, "anonymous");
        assert_eq!(report.rows[0].total_tokens, 18);
    }

    #[tokio::test]
    async fn a_streamed_answer_is_relayed_byte_for_byte_and_not_counted() {
        // The other half of wave D's split: no buffering, no usage reading,
        // and the headers say so with zeros rather than with invented counts.
        // Two chunks because a one-chunk stream would not distinguish
        // "streamed" from "buffered then relayed as a single chunk".
        let exec = Arc::new(CannedExec(vec!["data: {\"a\":1}\n\n", "data: [DONE]\n\n"]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;

        assert_eq!(
            resp.headers()
                .get(TOKENS_IN_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("0"),
            "a streamed answer must not be counted: {:?}",
            resp.headers()
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body reads");
        assert_eq!(
            bytes.as_ref(),
            b"data: {\"a\":1}\n\ndata: [DONE]\n\n".as_ref(),
            "stream bytes must be identical to the upstream's"
        );
    }

    /// [`routed_under`], plus a live 1MB memory cache — the cache tests need a
    /// tier that actually stores, not a bigger fixture.
    fn routed_with_cache(exec: Arc<dyn ArExec>) -> AppState {
        Components {
            exec,
            cache_bytes: Some(Some(1 << 20)),
            ..Components::unconfigured(one_provider_config())
        }
        .into_state()
    }

    /// Consumes a response body so the cache tee's final poll — the one that
    /// stores the entry — actually runs. `drive` returns the response without
    /// polling the body, and an unpollled relay stores nothing.
    async fn drain_body(resp: Response) {
        let _ = axum::body::to_bytes(resp.into_body(), usize::MAX).await;
    }

    /// The canned completion every cache test replays: non-stream, JSON, a
    /// usage block the accounting path can read.
    const CANNED: &str = r#"{"id":"r1","choices":[{"message":{"role":"assistant","content":"hi"}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;

    #[tokio::test]
    async fn a_failover_the_client_sees_names_the_upstreams_code() {
        // Wave J1: the envelope is unchanged — same fields, same shape — but
        // the code is the provider's own, because the reference projects it
        // through an allowlist the same way rather than swallow it as
        // `upstream_unavailable`. `upstream_details`-style body passthrough is
        // stayed out of: the message stays router-authored, the code is the
        // one identifier a client may branch on, and the body keeps its
        // provider-account identifiers out of client reach.
        let exec = Arc::new(FailingExec(
            503,
            r#"{"error":{"code":"insufficient_quota","message":"over"}}"#,
        ));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()[axum::http::header::CONTENT_TYPE],
            "application/json",
            "a JSON error must say so (docs/22, B5)"
        );
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "insufficient_quota");
        assert_eq!(body["error"]["type"], "server_error");
    }

    /// One OpenAI chat SSE frame carrying `text` as its content delta.
    fn openai_frame(text: &str) -> Bytes {
        Bytes::from(format!(
            "data: {}\n\n",
            serde_json::json!({ "choices": [{ "delta": { "content": text } }] })
        ))
    }

    /// Answers the one continuation dispatch with a canned stream, and records what
    /// it was asked to send.
    struct ResumeExec {
        second: Mutex<Option<Upstream>>,
        seen: Mutex<Vec<String>>,
    }

    enum DeferredReply {
        Chunks(Vec<Bytes>),
        Pending,
    }

    struct DeferredExec {
        replies: Mutex<Vec<DeferredReply>>,
        calls: Mutex<usize>,
    }

    impl DeferredExec {
        fn new(replies: Vec<DeferredReply>) -> Self {
            Self {
                replies: Mutex::new(replies),
                calls: Mutex::new(0),
            }
        }

        fn calls(&self) -> usize {
            *self
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }

    impl ArExec for DeferredExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let mut calls = self
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *calls += 1;
            drop(calls);
            let reply = self
                .replies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(0);
            Box::pin(async move {
                match reply {
                    DeferredReply::Chunks(chunks) => {
                        Ok(Upstream::success(Box::pin(futures::stream::iter(chunks))))
                    }
                    DeferredReply::Pending => futures::future::pending().await,
                }
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    fn deferred_input(state: &AppState, exec: Arc<DeferredExec>, trace_id: &str) -> DeferredRelay {
        DeferredRelay {
            state: state.clone(),
            trace_id: trace_id.to_owned(),
            canonical: CanonicalRequest::new(
                "combo",
                Bytes::from_static(
                    br#"{"model":"combo","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                ),
            )
            .with_stream(true),
            chain: vec![ar_route::ChainTarget::new(
                ProviderId::new("p1"),
                Strng::from("m1"),
            )],
            exec,
            resilience: Arc::new(ar_route::Resilience::new()),
            lkgp: Arc::new(ar_route::LkgpPins::new()),
            max_attempts: 0,
            resilience_cfg: ar_route::AttemptResilience::full(),
            budget: Duration::from_secs(30),
        }
    }

    fn deferred_tee(
        state: AppState,
        relay: ChunkStream,
        serving: ServingAttribution,
    ) -> ChunkStream {
        Box::pin(UsageTee {
            inner: relay,
            scanner: UsageScanner::new(Dialect::OpenAi),
            state,
            key_id: "anonymous".to_owned(),
            serving,
            generation: 0,
            combo: "combo".to_owned(),
            session: None,
            dispatched: Instant::now(),
            first_byte: None,
        })
    }

    #[tokio::test]
    async fn a_deferred_reask_usage_joins_the_fresh_replacement_chain() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let exec = Arc::new(DeferredExec::new(vec![
            DeferredReply::Chunks(vec![Bytes::from_static(b"data: [DONE]\n\n")]),
            DeferredReply::Chunks(vec![
                openai_frame("replacement"),
                usage_frame(5, 2),
                Bytes::from_static(b"data: [DONE]\n\n"),
            ]),
        ]));
        let (relay, serving) = deferred_relay(deferred_input(&state, exec, "trace-deferred-reask"));
        let body = deferred_tee(state, relay, serving)
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(String::from_utf8_lossy(&body).contains("replacement"));

        let ledger = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let report = ledger.report(10).expect("usage report");
        assert_eq!(report.rows.len(), 1, "one final re-ask row: {report:?}");
        assert_eq!(report.rows[0].total_tokens, 7);
        assert_eq!(report.rows[0].provider, "p1");
        assert_eq!(report.rows[0].model, "m1");
        let correlation = ledger
            .usage_correlation(1)
            .expect("correlation read")
            .expect("usage row");
        assert_eq!(
            correlation.trace_id.as_deref(),
            Some("trace-deferred-reask")
        );
        let chain_ids = ledger
            .chain_ids_for_trace("trace-deferred-reask")
            .expect("trace chains");
        assert_eq!(
            chain_ids.len(),
            2,
            "initial and re-ask chains: {chain_ids:?}"
        );
        assert_ne!(chain_ids[0], chain_ids[1]);
        assert_eq!(correlation.chain_id.as_deref(), Some(chain_ids[1].as_str()));
        let dispatch_seq = correlation.serving_dispatch_seq.expect("serving dispatch");
        let dispatches = ledger
            .dispatches_for_chain("trace-deferred-reask", &chain_ids[1])
            .expect("re-ask dispatches");
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].record.dispatch_seq, dispatch_seq);
        assert_eq!(dispatches[0].record.provider, "p1");
        assert_eq!(dispatches[0].record.model, "m1");
        assert_eq!(
            dispatches[0].record.outcome,
            ar_tokens::DispatchOutcome::Succeeded
        );
    }

    #[tokio::test]
    async fn cancelling_a_deferred_call_terminates_telemetry_without_usage() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let exec = Arc::new(DeferredExec::new(vec![DeferredReply::Pending]));
        let (relay, serving) = deferred_relay(deferred_input(
            &state,
            Arc::clone(&exec),
            "trace-deferred-drop",
        ));
        let tee = deferred_tee(state, relay, serving);
        let task = tokio::spawn(async move { tee.collect::<Vec<_>>().await });
        for _ in 0..100 {
            if exec.calls() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(exec.calls(), 1, "the deferred dispatch started");
        task.abort();
        assert!(task.await.expect_err("cancelled body").is_cancelled());

        let ledger = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(ledger.report(10).expect("usage report").rows.is_empty());
        let chain_ids = ledger
            .chain_ids_for_trace("trace-deferred-drop")
            .expect("trace chains");
        assert_eq!(chain_ids.len(), 1);
        let dispatches = ledger
            .dispatches_for_chain("trace-deferred-drop", &chain_ids[0])
            .expect("cancelled dispatches");
        assert_eq!(dispatches.len(), 1);
        assert_eq!(
            dispatches[0].record.outcome,
            ar_tokens::DispatchOutcome::Aborted
        );
    }

    impl ArExec for ResumeExec {
        fn post_chat<'a>(
            &'a self,
            provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            self.seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!(
                    "{}|{}|{}",
                    provider.as_str(),
                    canonical.model,
                    String::from_utf8_lossy(&canonical.body)
                ));
            let next = self
                .second
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            Box::pin(async move {
                next.ok_or_else(|| ExecError::Transport("no second target".to_owned()))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    /// A first stream that sends `frames`, then is cut, and the continuation plan
    /// that would take over from it.
    fn cut_after(
        frames: Vec<Bytes>,
        second: Option<Upstream>,
    ) -> (ChunkStream, CutFlag, Continuation, Arc<ResumeExec>) {
        let exec = Arc::new(ResumeExec {
            second: Mutex::new(second),
            seen: Mutex::new(Vec::new()),
        });
        let plan = Continuation {
            exec: Arc::clone(&exec) as Arc<dyn ArExec>,
            body: Bytes::from(
                r#"{"model":"combo","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            targets: vec![ContinuationTarget {
                provider: ProviderId::new("p2"),
                model: Strng::from("m2"),
                continue_on_cut: true,
            }],
            chain: vec![ar_route::ChainTarget::new(
                ProviderId::new("p2"),
                Strng::from("m2"),
            )],
            resilience: Arc::new(ar_route::Resilience::new()),
            lkgp: Arc::new(ar_route::LkgpPins::new()),
            max_attempts: 0,
            resilience_cfg: ar_route::AttemptResilience::default(),
            deadline_budget: Duration::from_secs(30),
            requested_model: Strng::from("combo"),
            tool_calling: false,
            accounting: None,
        };
        let cut: CutFlag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        (Box::pin(futures::stream::iter(frames)), cut, plan, exec)
    }

    #[test]
    fn sent_text_should_read_a_frame_split_across_chunks() {
        let mut sent = SentText::default();
        let frame = openai_frame("Hi");
        let (head, tail) = frame.split_at(frame.len() / 2);
        sent.feed(head);
        sent.feed(tail);
        assert_eq!(sent.resumable(), Some("Hi"));
    }

    #[test]
    fn sent_text_should_refuse_to_resume_when_a_tool_call_was_sent() {
        let mut sent = SentText::default();
        sent.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0}]}}]}\n\n");
        assert_eq!(sent.resumable(), None);
    }

    /// A stream that delivered only reasoning finished cleanly, so nothing the
    /// cut paths reach ever looked at it: AR-8, measured 2026-11-29 live.
    #[test]
    fn sent_text_of_a_reasoning_only_stream_delivered_no_answer() {
        let mut sent = SentText::default();
        let thought = "very careful etymological analysis of the word river. ";
        for _ in 0..40 {
            sent.feed(
                format!(
                    "data: {}\n\n",
                    serde_json::json!({ "choices": [{ "delta": { "reasoning_content": thought } }] })
                )
                .as_bytes(),
            );
        }
        // The budget ran out mid-think, which is what the live upstream sends:
        // its reasoning frames carry no finish, and the closing frame names
        // `length` outside a decision delta.
        sent.feed(b"data: {\"choices\":[],\"finish_reason\":\"length\"}\n\n");
        sent.feed(b"data: [DONE]\n\n");
        // It finished, and its prefill is the reasoning — which is exactly the
        // trap: `resumable` sees text and says "continue it", when what the
        // client needs is a stream that says something.
        assert!(sent.finished, "the stream reached its finish reason");
        assert!(!sent.text.is_empty(), "the reasoning is text");
        assert!(
            sent.delivered_no_answer(),
            "reasoning is not an answer: this stream must be re-asked"
        );
    }

    #[test]
    fn sent_text_of_a_healthy_stream_delivered_an_answer() {
        let mut sent = SentText::default();
        sent.feed(&openai_frame("The river winds "));
        sent.feed(&openai_frame("through the valley."));
        sent.feed(b"data: [DONE]\n\n");
        assert!(!sent.delivered_no_answer());
    }

    #[test]
    fn sent_text_of_a_glued_stream_delivered_no_answer() {
        // The detokenizer glue-run the operator reported: the tokens are right,
        // the boundaries between them are gone, and three scripts arrive mashed
        // into one word.
        let glued = format!(
            "{}{}",
            "beginghiageогиse202matt hatrangersmis-hand-mediaHero701Mars",
            "competitivemediasupplynocturnal".repeat(4)
        )
        .replace(' ', "");
        let mut sent = SentText::default();
        sent.feed(&openai_frame(&glued));
        assert!(
            sent.delivered_no_answer(),
            "a run with no word boundary anywhere is not prose"
        );
        // And the false-positive side: a short answer, prose, a list, and CJK
        // that never had spaces to lose all read.
        let cjk = "这条河穿过山谷蜿蜒而流清晨的市集苏醒过来".repeat(12);
        for good in [
            "OK",
            "The river winds through the valley and the market wakes at dawn. ",
            &cjk,
        ] {
            let mut sent = SentText::default();
            sent.feed(&openai_frame(good));
            assert!(!sent.delivered_no_answer(), "{good} must not read as glued");
        }
    }

    /// The whole point: the relay re-asks the chain when a stream closes having
    /// said nothing, and the client reads one reply rather than an empty 200.
    ///
    /// This is the case that was reaching the operator: HTTP 200, 5687
    /// characters of reasoning, zero of content, `finish_reason: length` — a
    /// stream that was never cut and did finish, so the cut path above could
    /// not see it and `finished` being true made nothing look resumable.
    #[tokio::test]
    async fn resumed_should_re_ask_the_chain_when_a_stream_finished_without_an_answer() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("A real answer."),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, exec) = clean_end(vec![], Some(second));
        let (out, ends_cut) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(
            joined.contains("A real answer."),
            "the client reads the sibling's answer, not the empty stream: {joined}"
        );
        assert!(
            !ends_cut.load(std::sync::atomic::Ordering::SeqCst),
            "a healed reply ends the way an answer ends"
        );
        let seen = exec
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Re-asked, not continued: no assistant prefill, the original prompt.
        assert!(!seen[0].contains("assistant"), "no prefill to send");
        assert!(seen[0].contains(r#""content":"hi""#), "the original prompt");
    }

    /// A heal a client cannot see is not a heal.
    ///
    /// The first live deploy relayed the failed stream's `data: [DONE]` and then
    /// the sibling's frames, so the repaired body carried the answer *past* the
    /// end marker every OpenAI SDK stops at. Measured 2026-11-29: a
    /// reasoning-only reply was still served as one, with 3183 further
    /// characters of reasoning appended out of sight.
    #[tokio::test]
    async fn resumed_should_serve_a_healed_answer_where_a_client_will_read_it() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("The river winds through the valley."),
            Bytes::from("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _) = clean_end(vec![], Some(second));
        let (out, _) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        let answer = joined
            .find("The river winds")
            .expect("the sibling's answer is relayed");
        let done = joined.find("data: [DONE]").expect("the reply still ends");
        assert!(
            answer < done,
            "a reader stops at the first end marker, so the answer must precede it: {joined}"
        );
        // Exactly one end marker: the failed stream's was withheld and dropped.
        assert_eq!(
            joined.matches("data: [DONE]").count(),
            1,
            "one end, not one per stream: {joined}"
        );
    }

    /// If no sibling produces visible content, the relay must not let the
    /// original stream's `[DONE]` turn an empty 200 into an apparent success.
    /// The client sees a cut/error and can retry, even though the upstreams
    /// closed their own streams cleanly.
    #[tokio::test]
    async fn resumed_should_end_cut_when_no_sibling_produces_an_answer() {
        use futures::StreamExt;
        let reasoning_only = Upstream::success(Box::pin(futures::stream::iter(vec![
            Bytes::from(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"still thinking\"}}]}\n\n",
            ),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _) = clean_end(vec![], Some(reasoning_only));
        let (out, ends_cut) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(
            !joined.contains("data: [DONE]"),
            "a no-answer stream is an error, never a completed success: {joined}"
        );
        assert!(
            ends_cut.load(std::sync::atomic::Ordering::SeqCst),
            "the client is told the reply was cut and can retry"
        );
    }

    /// When nothing heals, the reply must be the upstream's own bytes. A reader
    /// that saw a different body would be reading a stream this code invented.
    #[tokio::test]
    async fn resumed_should_leave_an_empty_cut_for_the_stream_error_wrapper() {
        use futures::StreamExt;
        // A zero-token cut with no sibling to heal it. The end is withheld
        // through the attempt and released when the attempt fails.
        let (first, cut, plan, _) = cut_after(vec![], None);
        let (out, ends_cut) = resumed(first, cut, plan);
        let joined: Vec<u8> = out
            .map(|c: Bytes| c.to_vec())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(joined.is_empty(), "nothing was sent, so nothing is relayed");
        assert!(ends_cut.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// ROUTE-17 / D25: the classifier behind the relay's error-frame
    /// withholding. Only chunks that are *nothing but* error frames qualify —
    /// anything else errs toward relaying, because a parser's opinion is not
    /// proof of failure.
    #[test]
    fn chunk_is_error_only_should_judge_frames() {
        assert!(
            chunk_is_error_only(
                b"data: {\"error\":{\"message\":\"unavailable\",\"code\":404}}\n\n"
            ),
            "an SSE error event is error-only"
        );
        assert!(
            chunk_is_error_only(b"data: {\"error\":{\"code\":500}}\n\ndata: [DONE]\n\n"),
            "error frames plus the sentinel are still error-only"
        );
        assert!(
            chunk_is_error_only(br#"{"error":{"message":"nope","code":503}}"#),
            "a bare JSON error body is error-only"
        );
        assert!(
            !chunk_is_error_only(&openai_frame("hi")),
            "a content frame is an answer, never withheld"
        );
        assert!(
            !chunk_is_error_only(b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"),
            "a role frame is metadata, not an error"
        );
        assert!(
            !chunk_is_error_only(b"data: [DONE]\n\n"),
            "the sentinel alone is not an error"
        );
        assert!(
            !chunk_is_error_only(b"data: {\"err"),
            "a half-written frame cannot be judged — relay it"
        );
    }

    /// The deferred re-ask's delivered-count must not be fooled by a stream
    /// whose only bytes are the end sentinel.
    #[test]
    fn chunk_is_done_only_should_judge_sentinels() {
        assert!(chunk_is_done_only(b"data: [DONE]\n\n"));
        assert!(chunk_is_done_only(b"\ndata: [DONE]\n\n\n"));
        assert!(!chunk_is_done_only(&openai_frame("hi")));
        assert!(
            !chunk_is_done_only(b"data: {\"error\":{\"code\":500}}\n\n"),
            "an error frame is not a sentinel"
        );
        assert!(!chunk_is_done_only(b""), "empty is not a sentinel");
    }

    /// The incident shape end-to-end: the first target's stream opens with an
    /// upstream error frame wearing a 200. The frame must never reach the
    /// client — the relay withholds it, counts the stream as having delivered
    /// nothing, and the heal re-asks the chain.
    #[tokio::test]
    async fn resumed_should_withhold_an_upstream_error_frame_and_re_ask() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("A real answer."),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _exec) = cut_after(
            vec![
                Bytes::from(
                    "data: {\"error\":{\"message\":\"This model is unavailable for free\",\"code\":404}}\n\n",
                ),
                Bytes::from("data: [DONE]\n\n"),
            ],
            Some(second),
        );
        // A clean end, not a cut: the error stream finished on its own `[DONE]`.
        cut.store(false, std::sync::atomic::Ordering::SeqCst);
        let (out, ends_cut) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(
            joined.contains("A real answer."),
            "the sibling's answer reaches the client: {joined}"
        );
        assert!(
            !joined.contains("unavailable"),
            "the upstream's error text must never cross the relay: {joined}"
        );
        assert!(!ends_cut.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// Once real text has crossed, a later error frame is mid-stream news —
    /// withholding it would hide the upstream's own account of what happened,
    /// so it relays like every other post-answer byte.
    #[tokio::test]
    async fn resumed_should_pass_a_mid_stream_error_frame_through() {
        use futures::StreamExt;
        let (first, cut, plan, _exec) = cut_after(
            vec![
                openai_frame("partial "),
                Bytes::from("data: {\"error\":{\"message\":\"late failure\",\"code\":500}}\n\n"),
                Bytes::from("data: [DONE]\n\n"),
            ],
            None,
        );
        cut.store(false, std::sync::atomic::Ordering::SeqCst);
        let (out, _ends_cut) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(joined.contains("partial"), "the answer prefix relays");
        assert!(
            joined.contains("late failure"),
            "and so does the upstream's mid-stream error: {joined}"
        );
    }

    #[test]
    fn stream_tail_should_withhold_the_end_until_it_is_judged() {
        let mut tail = StreamTail::default();
        let relayed = tail
            .feed(&openai_frame("The river winds "))
            .unwrap_or_default();
        assert_eq!(
            String::from_utf8_lossy(&relayed),
            String::from_utf8_lossy(&openai_frame("The river winds ")),
            "text is never withheld"
        );
        assert!(
            tail.feed(b"data: [DONE]\n\n").is_none(),
            "the end is withheld, not relayed"
        );
        let released = tail.release().expect("the withheld end is released");
        assert!(
            String::from_utf8_lossy(&released).contains("data: [DONE]"),
            "and it is released in full when the stream stands"
        );
        assert!(tail.release().is_none(), "released once, not twice");
    }

    #[test]
    fn stream_tail_should_hold_a_finish_frame_the_stream_ends_on() {
        let mut tail = StreamTail::default();
        let finish = b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
        assert!(tail.feed(finish).is_none(), "a bare finish frame is held");
        let released = String::from_utf8_lossy(&tail.release().unwrap_or_default()).into_owned();
        assert!(released.contains("finish_reason"), "and released intact");
        // The live truncation shape, which reports the stop outside a choice.
        let mut tail = StreamTail::default();
        assert!(
            tail.feed(b"data: {\"choices\":[],\"finish_reason\":\"length\"}\n\n")
                .is_none(),
            "a spent budget is still an end"
        );
    }

    #[test]
    fn stream_tail_should_keep_a_frame_that_carries_the_last_words() {
        let mut tail = StreamTail::default();
        // Some providers put the final token and the finish marker in one frame.
        // Withholding it would withhold the client's only text.
        let both = openai_frame("river");
        assert!(tail.feed(&both).is_some(), "text is never withheld");
    }

    #[test]
    fn stream_tail_should_join_a_line_split_across_chunks() {
        let mut tail = StreamTail::default();
        assert!(
            tail.feed(b"data: {\"choices\":[{\"delta\":").is_none(),
            "a half line is not relayed"
        );
        let rest = b"{\"content\":\"hi\"}}]}\n\n";
        assert_eq!(
            String::from_utf8_lossy(&tail.feed(rest).unwrap_or_default()),
            format!(
                "data: {}\n\n",
                r#"{"choices":[{"delta":{"content":"hi"}}]}"#
            ),
            "and the whole line is relayed once it is complete"
        );
    }

    /// A stream that finished cleanly on reasoning alone. Unlike [`cut_after`]
    /// the cut flag is left false and the frames reach their finish reason,
    /// which is the whole shape of AR-8.
    fn clean_end(
        frames: Vec<Bytes>,
        second: Option<Upstream>,
    ) -> (ChunkStream, CutFlag, Continuation, Arc<ResumeExec>) {
        let thought = "a very careful etymological analysis of the word river. ";
        let mut body = frames;
        for _ in 0..40 {
            body.push(Bytes::from(format!(
                "data: {}\n\n",
                serde_json::json!({ "choices": [{ "delta": { "reasoning_content": thought } }] })
            )));
        }
        // The frame that closes the stream on truncation, the shape the live
        // upstream sent: `finish_reason: length` outside a decision delta.
        body.push(Bytes::from(
            "data: {\"choices\":[],\"finish_reason\":\"length\"}\n\n",
        ));
        let exec = Arc::new(ResumeExec {
            second: Mutex::new(second),
            seen: Mutex::new(Vec::new()),
        });
        let plan = Continuation {
            exec: Arc::clone(&exec) as Arc<dyn ArExec>,
            body: Bytes::from(
                r#"{"model":"combo","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            targets: vec![ContinuationTarget {
                provider: ProviderId::new("p2"),
                model: Strng::from("m2"),
                continue_on_cut: true,
            }],
            chain: vec![ar_route::ChainTarget::new(
                ProviderId::new("p2"),
                Strng::from("m2"),
            )],
            resilience: Arc::new(ar_route::Resilience::new()),
            lkgp: Arc::new(ar_route::LkgpPins::new()),
            max_attempts: 0,
            resilience_cfg: ar_route::AttemptResilience::default(),
            deadline_budget: Duration::from_secs(30),
            requested_model: Strng::from("combo"),
            tool_calling: false,
            accounting: None,
        };
        // Not cut: the upstream reported a normal end of stream.
        let cut: CutFlag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        (Box::pin(futures::stream::iter(body)), cut, plan, exec)
    }

    fn usage_frame(prompt: u64, completion: u64) -> Bytes {
        Bytes::from(format!(
            "data: {}\n\n",
            serde_json::json!({
                "choices": [],
                "usage": {"prompt_tokens": prompt, "completion_tokens": completion}
            })
        ))
    }

    /// Runs a continuation through the same single outer tee the HTTP path uses.
    fn accounted_continuation(
        first: ChunkStream,
        cut: CutFlag,
        mut plan: Continuation,
        state: AppState,
    ) -> (ChunkStream, CutFlag) {
        let serving = ServingAttribution::new(
            &ProviderId::new("p1"),
            &Strng::from("m1"),
            1,
            crate::telemetry::ChainObservation::default(),
        );
        plan.accounting = Some(ContinuationAccounting {
            state: state.clone(),
            trace_id: "trace-continuation".to_owned(),
            serving: serving.clone(),
        });
        let (inner, ends_cut) = resumed(first, cut, plan);
        (
            Box::pin(UsageTee {
                inner,
                scanner: UsageScanner::new(Dialect::OpenAi),
                state,
                key_id: "anonymous".to_owned(),
                serving,
                generation: 0,
                combo: "combo".to_owned(),
                session: None,
                dispatched: Instant::now(),
                first_byte: None,
            }),
            ends_cut,
        )
    }

    fn assert_continuation_row(ledger: &Mutex<ar_tokens::Ledger>, expected_tokens: u32) {
        let row = only_row(ledger).expect("one final continuation usage row");
        assert_eq!(row.total_tokens, expected_tokens);
        assert_eq!(row.provider, "p2");
        assert_eq!(row.model, "m2");
        let ledger = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let correlation = ledger
            .usage_correlation(1)
            .expect("correlation read")
            .expect("usage row");
        assert_eq!(correlation.trace_id.as_deref(), Some("trace-continuation"));
        let chain_id = correlation.chain_id.as_deref().expect("chain id");
        let dispatch_seq = correlation.serving_dispatch_seq.expect("serving dispatch");
        let dispatches = ledger
            .dispatches_for_chain("trace-continuation", chain_id)
            .expect("chain dispatches");
        assert_eq!(dispatches.len(), 1);
        assert_eq!(dispatches[0].record.dispatch_seq, dispatch_seq);
        assert_eq!(dispatches[0].record.provider, "p2");
        assert_eq!(dispatches[0].record.model, "m2");
        assert_eq!(
            dispatches[0].record.outcome,
            ar_tokens::DispatchOutcome::Succeeded
        );
    }

    #[tokio::test]
    async fn a_healed_stream_records_only_the_replacement_usage_and_dispatch() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("healed"),
            usage_frame(5, 2),
            Bytes::from("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _) = clean_end(vec![usage_frame(99, 40)], Some(second));
        let (tee, ends_cut) = accounted_continuation(first, cut, plan, state);
        let _ = tee.collect::<Vec<_>>().await;
        assert!(!ends_cut.load(std::sync::atomic::Ordering::SeqCst));
        assert_continuation_row(&ledger, 7);
    }

    #[tokio::test]
    async fn a_prefill_continuation_records_its_direct_serving_dispatch() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("lo"),
            usage_frame(3, 4),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _) =
            cut_after(vec![openai_frame("Hel"), usage_frame(80, 30)], Some(second));
        let (tee, ends_cut) = accounted_continuation(first, cut, plan, state);
        let _ = tee.collect::<Vec<_>>().await;
        assert!(!ends_cut.load(std::sync::atomic::Ordering::SeqCst));
        assert_continuation_row(&ledger, 7);
    }

    #[tokio::test]
    async fn a_failed_heal_does_not_record_uncommitted_candidate_usage() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let candidate = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("partial candidate"),
            usage_frame(50, 20),
        ])));
        let (first, cut, plan, _) = clean_end(vec![usage_frame(99, 40)], Some(candidate));
        let (tee, ends_cut) = accounted_continuation(first, cut, plan, state);
        let _ = tee.collect::<Vec<_>>().await;
        assert!(ends_cut.load(std::sync::atomic::Ordering::SeqCst));
        assert!(only_row(&ledger).is_none());
    }

    #[tokio::test]
    async fn dropping_a_stream_before_its_terminal_poll_records_no_usage() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let state = routed_with_ledger(Arc::new(CannedExec(vec![])), Arc::clone(&ledger));
        let serving = ServingAttribution::new(
            &ProviderId::new("p"),
            &Strng::from("m"),
            1,
            crate::telemetry::ChainObservation::default(),
        );
        let mut tee = UsageTee {
            inner: Box::pin(futures::stream::iter(vec![usage_frame(11, 7)])),
            scanner: UsageScanner::new(Dialect::OpenAi),
            state,
            key_id: "anonymous".to_owned(),
            serving,
            generation: 0,
            combo: "m".to_owned(),
            session: None,
            dispatched: Instant::now(),
            first_byte: None,
        };
        let _ = tee.next().await;
        drop(tee);
        assert!(only_row(&ledger).is_none());
    }

    #[test]
    fn request_uses_tools_should_detect_tool_traffic() {
        assert!(request_uses_tools(
            br#"{"model":"m","tools":[{"type":"function","function":{"name":"f"}}],"messages":[]}"#
        ));
        assert!(request_uses_tools(
            br#"{"model":"m","messages":[{"role":"assistant","tool_calls":[{"id":"1"}]}]}"#
        ));
        assert!(request_uses_tools(
            br#"{"model":"m","messages":[{"role":"tool","content":"out"}]}"#
        ));
        assert!(request_uses_tools(
            br#"{"model":"m","functions":[{"name":"f"}]}"#
        ));
    }

    #[test]
    fn request_uses_tools_should_pass_plain_chat() {
        assert!(!request_uses_tools(
            br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#
        ));
        // The word "tool" inside prompt text is not a declaration.
        assert!(!request_uses_tools(
            br#"{"model":"m","messages":[{"role":"user","content":"explain tools"}]}"#
        ));
        assert!(!request_uses_tools(b"not json"));
    }

    #[test]
    fn resume_body_should_append_the_prefill_and_retarget_the_model() {
        let body = resume_body(
            br#"{"model":"combo","messages":[{"role":"user","content":"hi"}]}"#,
            "Hel",
            "m2",
        )
        .expect("an OpenAI body resumes");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            v["messages"][1],
            serde_json::json!({"role":"assistant","content":"Hel","prefix":true})
        );
    }

    #[tokio::test]
    async fn resumed_should_splice_the_second_target_when_the_first_is_cut() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("lo"),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        let (first, cut, plan, _) = cut_after(vec![openai_frame("Hel")], Some(second));
        let (out, _) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(joined.contains("Hel") && joined.contains("lo") && joined.contains("[DONE]"));
    }

    #[tokio::test]
    async fn resumed_should_send_the_partial_text_as_prefill_to_the_second_target() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(Vec::<Bytes>::new())));
        let (first, cut, plan, exec) = cut_after(vec![openai_frame("Hel")], Some(second));
        let (out, _) = resumed(first, cut, plan);
        let _ = out.collect::<Vec<_>>().await;
        let seen = exec
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            seen.len() == 1
                && seen[0].starts_with("p2|m2|")
                && seen[0].contains(r#""content":"Hel""#)
        );
    }

    #[tokio::test]
    async fn resumed_should_end_cut_when_no_second_target_answers() {
        use futures::StreamExt;
        let (first, cut, plan, _) = cut_after(vec![openai_frame("Hel")], None);
        let (out, ends_cut) = resumed(first, cut, plan);
        let _ = out.collect::<Vec<_>>().await;
        assert!(ends_cut.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn resumed_should_heal_zero_token_cut_by_dispatching_sibling_targets() {
        use futures::StreamExt;
        let second = Upstream::success(Box::pin(futures::stream::iter(vec![
            openai_frame("Healed without prefill!"),
            Bytes::from("data: [DONE]\n\n"),
        ])));
        // First stream sent only keepalive line, 0 text tokens, then cut
        let (first, cut, plan, exec) =
            cut_after(vec![Bytes::from(": keepalive\n\n")], Some(second));
        let (out, ends_cut) = resumed(first, cut, plan);
        let joined: String = out
            .map(|c: Bytes| String::from_utf8_lossy(&c).into_owned())
            .collect::<Vec<_>>()
            .await
            .concat();
        assert!(joined.contains("Healed without prefill!"));
        assert!(joined.contains("[DONE]"));
        assert!(!ends_cut.load(std::sync::atomic::Ordering::SeqCst));
        let seen = exec
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert_eq!(seen.len(), 1);
        // Original body dispatched without assistant prefix prefill
        assert!(!seen[0].contains("assistant"));
        assert!(seen[0].contains(r#""content":"hi""#));
    }

    fn cut_rows(cut: bool) -> usize {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let record = CutRecord {
            sink: FailureSink {
                ledger: Some(Arc::clone(&ledger)),
                key_id: "k1".to_owned(),
            },
            provider: "p".to_owned(),
            model: "jev".to_owned(),
            cut: Arc::new(std::sync::atomic::AtomicBool::new(cut)),
        };
        drop(record);
        let filter = ar_tokens::LogFilter {
            days: 30,
            model: None,
            provider: None,
            errors_only: true,
            limit: 10,
            offset: 0,
        };
        ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .log(&filter)
            .expect("log")
            .len()
    }

    #[test]
    fn cut_record_should_log_one_failure_when_the_body_was_cut() {
        assert_eq!(cut_rows(true), 1);
    }

    #[test]
    fn cut_record_should_log_nothing_when_the_body_finished_clean() {
        assert_eq!(cut_rows(false), 0);
    }

    #[tokio::test]
    async fn a_failed_request_names_the_provider_the_chain_tried() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(FailingExec(502, r#"{"error":{"message":"down"}}"#));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let _ = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let filter = ar_tokens::LogFilter {
            days: 30,
            model: Some("m"),
            provider: None,
            errors_only: true,
            limit: 10,
            offset: 0,
        };
        let rows = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .log(&filter)
            .expect("log");
        assert_eq!(rows[0].provider, "p");
    }

    #[tokio::test]
    async fn a_failed_request_lands_in_the_failure_log_with_the_model_asked_for() {
        let ledger = Arc::new(Mutex::new(
            ar_tokens::Ledger::open_in_memory().expect("in-memory ledger"),
        ));
        let exec = Arc::new(FailingExec(502, r#"{"error":{"message":"down"}}"#));
        let router = crate::app::app(routed_with_ledger(exec, Arc::clone(&ledger)));
        let _ = drive(
            &router,
            chat(
                r#"{"model":"jev","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let filter = ar_tokens::LogFilter {
            days: 30,
            model: Some("jev"),
            provider: None,
            errors_only: true,
            limit: 10,
            offset: 0,
        };
        let rows = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .log(&filter)
            .expect("log");
        assert_eq!(rows.len(), 1);
    }

    #[tokio::test]
    async fn a_streamed_failure_is_json_not_an_event_stream() {
        // docs/22, B5: an SSE client that gets a JSON 502 must be able to tell it
        // is not a stream, so the content type says what the body is.
        let exec = Arc::new(FailingExec(502, r#"{"error":{"message":"down"}}"#));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()[axum::http::header::CONTENT_TYPE],
            "application/json"
        );
    }

    #[tokio::test]
    async fn chain_exhaustion_is_service_level_not_the_last_upstreams_status() {
        // B2 ruling (2026-12-07): a transient upstream flake must not reach the
        // client as the upstream's own 4xx — an echoed 422 reads as "your
        // request is bad" and clients/proxies do not retry it. Only a 400,
        // where every upstream rejected the request itself, still passes.
        let exec = Arc::new(FailingExec(422, r#"{"error":{"message":"flaky"}}"#));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "upstream_unavailable");
        assert_eq!(body["error"]["type"], "server_error");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("all providers failed")),
            "the message still names the chain: {body}"
        );
    }

    #[tokio::test]
    async fn a_unanimous_upstream_400_still_reaches_the_client_as_400() {
        // The one status that asks the client to change the request: context
        // length and capability rejections must not be laundered into a 503
        // the client would retry unchanged.
        let exec = Arc::new(FailingExec(
            400,
            r#"{"error":{"message":"context length exceeded"}}"#,
        ));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "upstream_request_rejected");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("all providers rejected")),
            "the message still names the chain: {body}"
        );
    }

    #[tokio::test]
    async fn an_unknown_upstream_code_collapses_to_the_router_default() {
        // The other half of the projection: a provider-invented identifier
        // reaches the client only after collapsing to the status-derived
        // default, exactly as the reference's allowlist behaves for unknowns.
        let exec = Arc::new(FailingExec(503, r#"{"error":{"code":"weird_error"}}"#));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], "upstream_unavailable");
    }

    #[tokio::test]
    async fn a_disconnected_client_takes_the_upstream_stream_with_it() {
        // Wave I1's pin, one half: a client that hangs up aborts the upstream
        // read, by construction rather than by a cancellation channel — the
        // relay chain owns the upstream stream, so dropping the response drops
        // the read. The flag lives in the stream itself so the assertion
        // observes the exact object the upstream connection is, and not a
        // proxy that could outlive it.
        use futures::Stream;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Poll};

        /// A stream that never yields and never ends, and says so when it is
        /// dropped: the shape of an upstream that is between frames.
        struct GuardedStream(Arc<AtomicBool>);

        impl Stream for GuardedStream {
            type Item = Bytes;

            fn poll_next(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut Context<'_>,
            ) -> Poll<Option<Bytes>> {
                Poll::Pending
            }
        }

        impl Drop for GuardedStream {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        struct HangingExec(Arc<AtomicBool>);

        impl ArExec for HangingExec {
            fn post_chat<'a>(
                &'a self,
                _provider: &'a ProviderId,
                _canonical: &'a CanonicalRequest,
            ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>>
            {
                let guarded = GuardedStream(Arc::clone(&self.0));
                Box::pin(async move { Ok(Upstream::success(Box::pin(guarded))) })
            }

            fn post_media<'a>(
                &'a self,
                _provider: &'a ProviderId,
                _model: Option<&'a str>,
                _endpoint: &'a str,
                _content_type: &'a str,
                _body: &'a [u8],
            ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>>
            {
                Box::pin(
                    async move { Err(ExecError::Transport("no media in this fixture".to_owned())) },
                )
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let exec = Arc::new(HangingExec(Arc::clone(&dropped)));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        assert_eq!(
            resp.headers().get(axum::http::header::CONTENT_TYPE),
            Some(&axum::http::HeaderValue::from_static("text/event-stream")),
            "the fixture must stream for the disconnect to mean anything"
        );
        drop(resp);
        assert!(
            dropped.load(Ordering::Relaxed),
            "the upstream stream outlived the client that hung up"
        );
    }

    #[tokio::test]
    async fn a_trailing_chunk_after_the_terminator_does_not_claim_truncation() {
        // Several upstreams close with `[DONE]` and then one more frame — an
        // empty keep-alive, or a usage-only tail. Reading "did the LAST chunk
        // carry the terminator" made ar emit its truncation error *after*
        // `data: [DONE]`, which is what opencode reports as "the upstream
        // stream ended before it was complete".
        let exec = Arc::new(CannedExec(vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: [DONE]\n\n",
            "data: {}\n\n",
        ]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("the relay ends when the upstream does");
        let relayed = String::from_utf8_lossy(&bytes);
        assert!(
            !relayed.contains("stream_error"),
            "a terminated stream was called truncated: {relayed}"
        );
        assert!(
            relayed.contains("[DONE]"),
            "the terminator was not relayed: {relayed}"
        );
    }

    #[tokio::test]
    async fn a_stream_that_dies_mid_flight_is_described_in_band() {
        // Wave I1's pin, other half: an upstream that ends without its
        // terminator is named to the client in the dialect's own error frame
        // — the keepalive's truncation signal, end to end through the relay —
        // so a silent clean close is not the client's only experience of a
        // cut-off generation.
        let exec = Arc::new(CannedExec(vec!["data: {\"delta\":\"x\"}\n\n"]));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("the relay ends when the upstream does");
        let relayed = String::from_utf8_lossy(&bytes);
        assert!(
            relayed.contains("stream_error"),
            "a truncated stream was not described: {relayed}"
        );
    }

    #[tokio::test]
    async fn a_no_cache_header_kills_both_cache_sides() {
        // The reference's both-sides bypass, strict-"true" grammar: both
        // spellings must answer `bypass` and neither may leave an entry —
        // two dispatches for two requests is the proof nothing was served.
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_with_cache(exec));
        let body = r#"{"model":"m","messages":[{"role":"user","content":"once"}]}"#;

        let first = drive(&router, chat(body, &[("x-ar-no-cache", "true")])).await;
        let second = drive(&router, chat(body, &[("x-omniroute-no-cache", "true")])).await;
        assert_eq!(
            first
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("bypass")
        );
        assert_eq!(
            second
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("bypass")
        );
        assert_eq!(
            recorder.lock().expect("recorder lock").len(),
            2,
            "a no-cache request stored or served an entry"
        );
    }

    #[tokio::test]
    async fn a_no_store_header_reads_but_writes_nothing() {
        // The write-side kill: the first request's lookup answers `miss`, the
        // second (same body, no header) must also answer `miss` — the entry the
        // first would have written is the one `no-store` refused — and the
        // third+fourth pair prove the cache in this fixture does hit when a
        // store was allowed, so the second `miss` is the header's doing.
        let exec = Arc::new(CannedExec(vec![CANNED]));
        let router = crate::app::app(routed_with_cache(exec));
        let body = r#"{"model":"m","messages":[{"role":"user","content":"once"}]}"#;

        let first = drive(&router, chat(body, &[("x-ar-cache-no-store", "true")])).await;
        let first_verdict = first
            .headers()
            .get(CACHE_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        // The tee's final poll is where the no-store refusal lives, so the body
        // must actually be read for the request to have *attempted* a store.
        drain_body(first).await;
        let second = drive(&router, chat(body, &[])).await;
        assert_eq!(
            first_verdict.as_deref(),
            Some("miss"),
            "no-store must not kill the lookup"
        );
        assert_eq!(
            second
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("miss"),
            "the no-store request left an entry behind"
        );

        let other = r#"{"model":"m","messages":[{"role":"user","content":"twice"}]}"#;
        drain_body(drive(&router, chat(other, &[])).await).await;
        let hit = drive(&router, chat(other, &[])).await;
        assert_eq!(
            hit.headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("hit"),
            "the fixture cache never hits, so this test proves nothing"
        );
    }

    #[test]
    fn request_key_should_change_when_the_served_target_changes() {
        use super::request_key;
        // K4: a combo retargeted in config keeps its alias. The key must follow
        // the target that answers, or the old target's reply is replayed.
        let canonical = ar_route::CanonicalRequest::new("combo", Bytes::from_static(b"{}"));
        let before = request_key(
            &canonical,
            "openai/gpt-a",
            "anonymous",
            None,
            Dialect::OpenAi,
        );
        let after = request_key(
            &canonical,
            "anthropic/claude-b",
            "anonymous",
            None,
            Dialect::OpenAi,
        );
        assert_ne!(before, after);
        assert_eq!(
            before,
            request_key(
                &canonical,
                "openai/gpt-a",
                "anonymous",
                None,
                Dialect::OpenAi
            )
        );
    }

    #[test]
    fn request_key_should_differ_by_dialect_when_the_same_reply_is_served() {
        use super::request_key;
        // A re-framed reply is stored in its client's dialect, so an OpenAI
        // client and an Anthropic client sending one request must not share a key.
        let canonical = ar_route::CanonicalRequest::new("combo", Bytes::from_static(b"{}"));
        let openai = request_key(
            &canonical,
            "openai/gpt-a",
            "anonymous",
            None,
            Dialect::OpenAi,
        );
        let anthropic = request_key(
            &canonical,
            "openai/gpt-a",
            "anonymous",
            None,
            Dialect::Anthropic,
        );
        assert_ne!(openai, anthropic);
    }

    #[test]
    fn storable_reply_should_refuse_a_fallback_under_the_winners_key() {
        // K4: the winner is planned, a fallback answers. Its reply must not be
        // stored under the winner's key, where it would outlive the winner's recovery.
        assert!(!super::storable_reply(
            Some("openai/gpt-a"),
            "anthropic/claude-b"
        ));
        assert!(super::storable_reply(Some("openai/gpt-a"), "openai/gpt-a"));
        assert!(super::storable_reply(None, "anthropic/claude-b"));
    }

    #[tokio::test]
    async fn a_cache_key_header_namespaces_entries() {
        // The same body under different caller-key segments is two entries;
        // the same segment under either spelling is one. The alias spelling on
        // the second request and the native on the third is the probe that both
        // fold into the digest identically.
        let exec = Arc::new(CannedExec(vec![CANNED]));
        let router = crate::app::app(routed_with_cache(exec));
        let body = r#"{"model":"m","messages":[{"role":"user","content":"once"}]}"#;

        drain_body(drive(&router, chat(body, &[])).await).await;
        let namespaced = drive(
            &router,
            chat(body, &[("x-omniroute-cache-key", "tenant-b")]),
        )
        .await;
        let namespaced_verdict = namespaced
            .headers()
            .get(CACHE_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        drain_body(namespaced).await;
        assert_eq!(
            namespaced_verdict.as_deref(),
            Some("miss"),
            "the caller-key segment did not enter the digest"
        );
        let same_segment = drive(&router, chat(body, &[("x-ar-cache-key", "tenant-b")])).await;
        assert_eq!(
            same_segment
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("hit"),
            "the two spellings of one segment must fold identically"
        );
    }

    #[tokio::test]
    async fn a_cache_ttl_header_shortens_but_never_extends_an_entry() {
        // The ms form (`150000`) asks for 150ms: after it lapses the entry is
        // gone. The seconds form asking for centuries must be clamped to the
        // policy's own lifetime — the entry it writes still answers `hit` here
        // because the clamp is what kept it from being the asked-for one.
        let exec = Arc::new(CannedExec(vec![CANNED]));
        let router = crate::app::app(routed_with_cache(exec));
        let short = r#"{"model":"m","messages":[{"role":"user","content":"short"}]}"#;
        let long = r#"{"model":"m","messages":[{"role":"user","content":"long"}]}"#;

        // The seconds form (`1`) is the only way to ask for a short entry: the
        // reference's heuristic reads anything at or under `100_000` as
        // seconds, so a sub-second TTL is not expressible — the ms form starts
        // at ~100s. After the 1s entry lapses the lookup must miss.
        drain_body(drive(&router, chat(short, &[("x-ar-cache-ttl", "1")])).await).await;
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let expired = drive(&router, chat(short, &[])).await;
        assert_eq!(
            expired
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("miss"),
            "the caller TTL did not shorten the entry"
        );

        drain_body(drive(&router, chat(long, &[("x-ar-cache-ttl", "999999999")])).await).await;
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let clamped = drive(&router, chat(long, &[])).await;
        assert_eq!(
            clamped
                .headers()
                .get(CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("hit"),
            "the clamp must hold: a century-long request still answers within the policy lifetime"
        );
    }

    #[tokio::test]
    async fn savings_tokens_count_exactly_what_compression_removed() {
        // The savings header is a counted promise: the exact BPE count of the
        // text compression removed, not a character-based estimate. The
        // guard proves caveman actually rewrote this content — without it,
        // `0 == 0` would pass on a body compression never touched.
        let long = "Please summarize the following text for me. ".repeat(60);
        let body = format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":{}}}]}}"#,
            serde_json::to_string(&long).expect("message serializes"),
        );
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(&body, &[("x-ar-compression", "engine:caveman")]),
        )
        .await;
        let forwarded = recorder
            .lock()
            .expect("recorder lock")
            .pop()
            .expect("the request reached dispatch");
        let forwarded_json = serde_json::from_slice::<serde_json::Value>(&forwarded)
            .expect("the forwarded body is JSON");
        let after = forwarded_json["messages"][0]["content"]
            .as_str()
            .expect("the canonical content is a string");
        assert_ne!(after, long, "caveman did not rewrite the fixture content");
        let reported = resp
            .headers()
            .get(SAVINGS_TOKENS_HEADER)
            .expect("savings ride the response")
            .to_str()
            .expect("ASCII")
            .parse::<u32>()
            .expect("the header is an integer");
        assert_eq!(
            reported,
            ar_tokens::count_text(&long) - ar_tokens::count_text(after),
            "the header must equal count(before) - count(after)"
        );
    }

    #[tokio::test]
    async fn an_omniroute_spelled_compression_header_is_honored() {
        // A client configured against OmniRoute sends `x-omniroute-compression`
        // and never learns the native name; the echo answering the engine it
        // named is the alias earning its two lines of routing.
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hey there partner"}]}"#,
                &[("x-omniroute-compression", "engine:caveman")],
            ),
        )
        .await;
        let echo = resp
            .headers()
            .get(COMPRESSION_ECHO)
            .expect("a 200 carries the compression echo");
        assert!(
            echo.to_str().expect("ASCII").contains("caveman"),
            "alias spelling was not honored: {echo:?}"
        );
    }

    #[tokio::test]
    async fn the_native_compression_spelling_wins_over_the_alias() {
        // `native > alias` is the precedence the alias resolver pins: a client
        // sending both spellings gets its native word, and the alias cannot
        // override it.
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hey there partner"}]}"#,
                &[
                    ("x-ar-compression", "engine:caveman"),
                    ("x-omniroute-compression", "off"),
                ],
            ),
        )
        .await;
        let echo = resp
            .headers()
            .get(COMPRESSION_ECHO)
            .expect("a 200 carries the compression echo");
        assert!(
            echo.to_str().expect("ASCII").contains("caveman"),
            "the alias overrode the native spelling: {echo:?}"
        );
    }

    #[tokio::test]
    async fn forwards_an_over_budget_body_to_the_executor_unclamped() {
        // The accepted divergence `docs/audit-notes.md` (d) pins here: the
        // reference warns on an over-budget body rather than truncating it, so
        // dispatch never clamps. A body far past any plausible token budget
        // must reach the executor with the user's text intact — wiring
        // `clamp_to_budget` in with a default-on budget turns this red before
        // it silently shortens a request.
        let long = "the quick brown fox. ".repeat(600);
        let body = format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":{}}}]}}"#,
            serde_json::to_string(&long).expect("message serializes"),
        );
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingExec(Arc::clone(&recorder)));
        let router = crate::app::app(routed_under(exec));
        drive(&router, chat(&body, &[])).await;
        let forwarded = recorder
            .lock()
            .expect("recorder lock")
            .pop()
            .expect("the request reached dispatch exactly once");
        assert!(
            String::from_utf8_lossy(&forwarded).contains(&long),
            "the forwarded body lost user text"
        );
    }

    // A JSON body on a chat route that is a valid canonical request reaches the
    // pipeline, where the null executor refuses and the chain-exhausted arm
    // answers 503. That 503 is the proof the body was translated rather than
    // refused at the edge — and the charset parameter is the interesting half,
    // since refusing it would break every client that sets one.
    #[tokio::test]
    async fn a_json_body_with_a_charset_reaches_the_pipeline() {
        let router = crate::app::app(routed());
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":true,"messages":[]}"#,
                &[("content-type", "application/json; charset=utf-8")],
            ),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the body was refused at the edge"
        );
    }

    // --- Accept forces streaming, through the router -------------------

    #[tokio::test]
    async fn a_sse_accept_header_reports_a_stream_even_with_no_stream_field() {
        // A client that sends no `stream` at all but names SSE gets a stream, and
        // `x-ar-cache: bypass` is the observable difference: a stream never looks.
        let router = crate::app::app(routed());
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[]}"#,
                &[("accept", "text/event-stream")],
            ),
        )
        .await;
        assert_eq!(
            resp.headers()
                .get(crate::routes::CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("bypass"),
            "the request was not treated as a stream"
        );
    }

    #[tokio::test]
    async fn an_explicit_stream_false_is_not_overridden_by_a_sse_accept_header() {
        let router = crate::app::app(routed());
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","stream":false,"messages":[]}"#,
                &[("accept", "text/event-stream")],
            ),
        )
        .await;
        assert_eq!(
            resp.headers()
                .get(crate::routes::CACHE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("miss"),
            "the body said JSON and Accept was only a fallback"
        );
    }

    #[test]
    fn stopped_at_ceiling_should_flag_length_in_each_dialect() {
        assert!(super::stopped_at_ceiling(
            br#"{"choices":[{"finish_reason":"length"}]}"#
        ));
        assert!(super::stopped_at_ceiling(
            br#"{"stop_reason":"max_tokens"}"#
        ));
        assert!(super::stopped_at_ceiling(
            br#"{"candidates":[{"finishReason":"MAX_TOKENS"}]}"#
        ));
    }

    #[test]
    fn stopped_at_ceiling_should_pass_a_complete_reply() {
        assert!(!super::stopped_at_ceiling(
            br#"{"choices":[{"finish_reason":"stop"}]}"#
        ));
        assert!(!super::stopped_at_ceiling(b"not json"));
    }

    #[tokio::test]
    async fn abort_on_cut_should_end_clean_only_when_not_cut() {
        use futures::StreamExt as _;
        use std::sync::atomic::Ordering;
        let chunks = || -> ar_route::ChunkStream {
            Box::pin(futures::stream::iter([Bytes::from_static(b"a")]))
        };
        let clean: Vec<_> = super::abort_on_cut(chunks(), Default::default())
            .collect()
            .await;
        assert!(clean.iter().all(Result::is_ok));

        let cut = ar_route::CutFlag::default();
        cut.store(true, Ordering::SeqCst);
        let cut_items: Vec<_> = super::abort_on_cut(chunks(), cut).collect().await;
        assert!(matches!(cut_items.last(), Some(Err(_))));
    }
    // --- EXEC-03C: native Gemini inbound (`/v1beta`) -------------------

    /// A POST to `path` with extra headers — [`post_to`] plus the header list
    /// the auth cases need.
    fn gemini_post(
        path: &str,
        body: &str,
        extra: &[(&str, &str)],
    ) -> axum::http::Request<axum::body::Body> {
        let mut req = post_to(path, body);
        for (name, value) in extra {
            req.headers_mut().insert(
                axum::http::HeaderName::try_from(*name).expect("header name"),
                HeaderValue::from_str(value).expect("header value"),
            );
        }
        req
    }

    /// The smallest valid Gemini request body.
    const GEMINI_CHAT: &str = r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;

    /// The OpenAI completion `unwrap_response` produces for a Gemini upstream,
    /// origin carrier included — built by the real translator so the fixture
    /// cannot drift from what `ar-exec` actually hands the pipeline.
    fn gemini_sourced_completion() -> &'static str {
        let reply = serde_json::json!({
            "responseId": "gem-r1",
            "modelVersion": "gemini-2.5-flash",
            "candidates": [{
                "content": {"role": "model", "parts": [
                    {"text": "thinking", "thought": true},
                    {"text": "answer", "thoughtSignature": "sig-text"},
                    {"functionCall": {"name": "read", "args": {"p": 1}},
                     "thoughtSignature": "sig-call"}
                ]},
                "finishReason": "STOP",
                "index": 0
            }],
            "usageMetadata": {
                "promptTokenCount": 5,
                "candidatesTokenCount": 3,
                "totalTokenCount": 8,
                "thoughtsTokenCount": 2
            }
        });
        let openai = ar_translate::gemini_response_to_openai(&reply, "m")
            .expect("a Gemini reply renders as a completion");
        Box::leak(serde_json::to_string(&openai).expect("json").into_boxed_str())
    }

    /// [`CannedExec`] for the non-stream arm: answers with one whole
    /// completion body instead of an SSE chunk.
    struct CompletionExec(&'static str);

    impl ArExec for CompletionExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            let body = self.0;
            Box::pin(async move {
                Ok(Upstream::success(Box::pin(futures::stream::once(
                    async move { Bytes::from_static(body.as_bytes()) },
                ))))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    /// [`CompletionExec`] that also records the canonical body it was handed,
    /// for the request-side pairing assertions.
    struct RecordingCompletionExec {
        seen: Arc<Mutex<Vec<Bytes>>>,
        reply: &'static str,
    }

    impl ArExec for RecordingCompletionExec {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ProviderId,
            canonical: &'a CanonicalRequest,
        ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
            self.seen
                .lock()
                .expect("recorder lock")
                .push(canonical.body.clone());
            let reply = self.reply;
            Box::pin(async move {
                Ok(Upstream::success(Box::pin(futures::stream::once(
                    async move { Bytes::from_static(reply.as_bytes()) },
                ))))
            })
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
            Box::pin(async move {
                Err(ExecError::Transport(
                    "no media dispatch in this fixture".to_owned(),
                ))
            })
        }
    }

    #[tokio::test]
    async fn gemini_generate_content_answers_in_the_gemini_shape_for_an_openai_upstream() {
        let exec = Arc::new(CompletionExec(OPENAI_COMPLETION));
        let router = crate::app::app(routed_under(exec));
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/m:generateContent", GEMINI_CHAT, &[]),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_of(resp).await;
        assert_eq!(body["candidates"][0]["content"]["role"], "model", "{body}");
        assert_eq!(
            body["candidates"][0]["content"]["parts"][0]["text"], "hi",
            "{body}"
        );
        assert_eq!(body["candidates"][0]["finishReason"], "STOP", "{body}");
        assert_eq!(body["usageMetadata"]["promptTokenCount"], 2, "{body}");
        assert_eq!(body["usageMetadata"]["candidatesTokenCount"], 1, "{body}");
    }

    #[tokio::test]
    async fn gemini_stream_generate_content_emits_gemini_sse_for_an_openai_upstream() {
        let exec = Arc::new(CannedExec(vec![
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n",
            "data: [DONE]\n\n",
        ]));
        let router = crate::app::app(routed_under(exec));
        // `?alt=sse` is the spelling the SDK sends; SSE is the only stream
        // encoding the method defines, so the suffix alone decided streaming.
        let resp = drive(
            &router,
            gemini_post(
                "/v1beta/models/m:streamGenerateContent?alt=sse",
                GEMINI_CHAT,
                &[],
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("\"candidates\""), "{text}");
        assert!(text.contains("\"finishReason\":\"STOP\""), "{text}");
        assert!(text.contains("\"usageMetadata\""), "{text}");
        assert!(!text.contains("[DONE]"), "{text}");
        assert!(!text.contains("chat.completion.chunk"), "{text}");
    }

    #[tokio::test]
    async fn gemini_generate_content_replays_thought_signatures_for_a_gemini_upstream() {
        // The whole point of the origin carrier: `unwrap_response` normalises
        // the reply to OpenAI on the way in, and a Gemini client still gets
        // its own `thought`/`thoughtSignature` parts back verbatim.
        let exec = Arc::new(CompletionExec(gemini_sourced_completion()));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::Gemini,
        ));
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/m:generateContent", GEMINI_CHAT, &[]),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("body is UTF-8");
        assert!(!text.contains("x_gemini_origin"), "{text}");
        let body: serde_json::Value = serde_json::from_str(&text).expect("JSON body");
        let parts = body["candidates"][0]["content"]["parts"]
            .as_array()
            .expect("parts array");
        assert_eq!(parts.len(), 3, "{body}");
        assert_eq!(parts[0]["thought"], true, "{body}");
        assert_eq!(parts[1]["thoughtSignature"], "sig-text", "{body}");
        assert_eq!(parts[2]["functionCall"]["name"], "read", "{body}");
        assert_eq!(parts[2]["thoughtSignature"], "sig-call", "{body}");
        assert_eq!(
            body["usageMetadata"]["thoughtsTokenCount"], 2,
            "{body}"
        );
        assert_eq!(body["candidates"][0]["finishReason"], "STOP", "{body}");
    }

    #[tokio::test]
    async fn openai_chat_strips_the_gemini_origin_carrier_for_a_gemini_upstream() {
        // The cross-provider strip: an OpenAI client on the same Gemini-served
        // reply must never see the carrier key the Gemini dialect reads.
        let exec = Arc::new(CompletionExec(gemini_sourced_completion()));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::Gemini,
        ));
        let resp = drive(
            &router,
            chat(
                r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
                &[],
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_of(resp).await;
        assert_eq!(body["object"], "chat.completion", "{body}");
        assert!(
            body.get("x_gemini_origin").is_none(),
            "the carrier leaked to an OpenAI client: {body}"
        );
    }

    #[tokio::test]
    async fn gemini_stream_generate_content_passes_a_gemini_upstream_through() {
        // Gemini wire to Gemini dialect is the one pair that needs no lift:
        // the frames the upstream wrote are the frames the client reads, so
        // signatures and thought parts survive byte for byte.
        let frames = [
            "data: {\"responseId\":\"g1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\",\"thoughtSignature\":\"sig-1\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":1,\"totalTokenCount\":3}}\n\n",
        ];
        let exec = Arc::new(CannedExec(frames.to_vec()));
        let router = crate::app::app(routed_on_wire(
            exec,
            ar_registry::WireFormat::Gemini,
        ));
        let resp = drive(
            &router,
            gemini_post(
                "/v1beta/models/m:streamGenerateContent",
                GEMINI_CHAT,
                &[],
            ),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::OK);
        let text = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads")
                .to_vec(),
        )
        .expect("the stream is UTF-8");
        assert!(text.contains("sig-1"), "{text}");
        assert!(text.contains("\"finishReason\":\"STOP\""), "{text}");
        assert!(text.contains("usageMetadata"), "{text}");
    }

    #[tokio::test]
    async fn gemini_function_call_and_response_pair_through_the_canonical_turn() {
        // A `functionCall` the model made and the `functionResponse` the
        // client sends back must arrive upstream as one assistant tool_calls
        // turn and one tool result, ids paired by the call's name.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let exec = Arc::new(RecordingCompletionExec {
            seen: Arc::clone(&seen),
            reply: OPENAI_COMPLETION,
        });
        let router = crate::app::app(routed_under(exec));
        let body = r#"{"contents":[
            {"role":"user","parts":[{"text":"run it"}]},
            {"role":"model","parts":[{"functionCall":{"name":"read","args":{"p":"x"}}}]},
            {"role":"user","parts":[{"functionResponse":{"name":"read","response":{"ok":true}}}]}
        ]}"#;
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/m:generateContent", body, &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let recorded = seen.lock().expect("recorder lock");
        assert_eq!(recorded.len(), 1, "one dispatch expected");
        let canonical: serde_json::Value =
            serde_json::from_slice(&recorded[0]).expect("canonical body is JSON");
        let messages = canonical["messages"].as_array().expect("messages");
        let tool_call = messages
            .iter()
            .find(|m| m["role"] == "assistant" && m["tool_calls"].is_array())
            .expect("an assistant tool_calls turn");
        assert_eq!(tool_call["tool_calls"][0]["function"]["name"], "read");
        let tool_result = messages
            .iter()
            .find(|m| m["role"] == "tool")
            .expect("a tool result turn");
        assert_eq!(
            tool_result["tool_call_id"],
            tool_call["tool_calls"][0]["id"],
            "the response must answer the call it names"
        );
    }

    #[tokio::test]
    async fn gemini_path_edge_cases_and_gemini_shaped_errors() {
        let exec = Arc::new(CompletionExec(OPENAI_COMPLETION));
        let router = crate::app::app(routed_under(exec));

        // The SDK's `models/` prefix names the same resource.
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/models/m:generateContent", GEMINI_CHAT, &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // An unknown action is a 404 in Google's envelope, not the OpenAI one.
        let resp = drive(
            &router,
            gemini_post(
                "/v1beta/models/m:bogusAction",
                GEMINI_CHAT,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["code"], 404, "{body}");
        assert_eq!(body["error"]["status"], "NOT_FOUND", "{body}");

        // No colon at all: the route itself does not exist.
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/m", GEMINI_CHAT, &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        // An empty model id is a malformed request, not a missing route.
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/:generateContent", GEMINI_CHAT, &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = body_of(resp).await;
        assert_eq!(body["error"]["status"], "INVALID_ARGUMENT", "{body}");
    }

    /// 32 bytes, the length `ar-keys` requires of a master key.
    const GEMINI_MASTER: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

    /// A token the armed gate accepts, minted through the gate itself.
    fn gemini_token() -> String {
        crate::keys::AuthGate::new(GEMINI_MASTER)
            .expect("master key")
            .issue_for_tests("key-1")
            .expect("token mints")
            .access
    }

    /// The one-provider server with the bearer gate armed in `Required` mode.
    fn gated_gemini_router(exec: Arc<dyn ArExec>) -> axum::Router {
        let mut config = one_provider_config();
        config.auth_mode = crate::config::AuthMode::Required;
        crate::app::app(
            Components {
                exec,
                master_key: Some(GEMINI_MASTER.to_vec()),
                ..Components::unconfigured(config)
            }
            .into_state(),
        )
    }

    #[tokio::test]
    async fn gemini_auth_accepts_x_goog_api_key_and_bearer() {
        for header in ["x-goog-api-key", "authorization"] {
            let exec = Arc::new(CompletionExec(OPENAI_COMPLETION));
            let router = gated_gemini_router(exec);
            let value = if header == "authorization" {
                format!("Bearer {}", gemini_token())
            } else {
                gemini_token()
            };
            let resp = drive(
                &router,
                gemini_post(
                    "/v1beta/models/m:generateContent",
                    GEMINI_CHAT,
                    &[(header, &value)],
                ),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK, "{header} refused");
        }
    }

    #[tokio::test]
    async fn gemini_auth_refuses_missing_bad_and_query_credentials() {
        // No credential at all.
        let router = gated_gemini_router(Arc::new(CompletionExec(OPENAI_COMPLETION)));
        let resp = drive(
            &router,
            gemini_post("/v1beta/models/m:generateContent", GEMINI_CHAT, &[]),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // A credential the gate did not sign.
        let router = gated_gemini_router(Arc::new(CompletionExec(OPENAI_COMPLETION)));
        let resp = drive(
            &router,
            gemini_post(
                "/v1beta/models/m:generateContent",
                GEMINI_CHAT,
                &[("x-goog-api-key", "not-a-token")],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // `?key=` is the spelling the real API accepts and this proxy does
        // not: the token is valid, the header is absent, so the gate refuses.
        let router = gated_gemini_router(Arc::new(CompletionExec(OPENAI_COMPLETION)));
        let resp = drive(
            &router,
            gemini_post(
                &format!("/v1beta/models/m:generateContent?key={}", gemini_token()),
                GEMINI_CHAT,
                &[],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn gemini_overlong_session_is_dropped_and_noted() {
        let exec = Arc::new(CompletionExec(OPENAI_COMPLETION));
        let router = crate::app::app(routed_under(exec));
        let session = "a".repeat(129);
        let resp = drive(
            &router,
            gemini_post(
                "/v1beta/models/m:generateContent",
                GEMINI_CHAT,
                &[("x-ar-session", &session)],
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let decision = header_of(resp.headers(), DECISION_HEADER);
        assert!(decision.contains("session=rejected"), "{decision}");
    }
}

/// A server whose combo table is `combo`, over providers `gemini`
/// (verified $0), `mistral` (D10 paid — `tosTier: "dead"`), and `alpha`
/// (unknown cost). Shared shape for the admission-gate tests.
#[cfg(test)]
mod gate_tests {
    use super::{chain, combo_gate};
    use crate::app::{AppState, Components};
    use crate::config::{ComboTarget, RouteCombo, ServerConfig};
    use ar_route::{CostCeiling, ProviderId, RouteGate, Strategy};

    fn gated_state(combo: RouteCombo) -> AppState {
        let mut config = ServerConfig::single(
            0,
            Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("gemini"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("gemini-2.5-flash"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("mistral"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("mistral-small-latest"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("alpha"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        config.combos = vec![combo];
        Components {
            ..Components::unconfigured(config)
        }
        .into_state()
    }

    fn gated_combo() -> RouteCombo {
        RouteCombo::new(
            "gated",
            Strategy::Priority,
            vec![
                ComboTarget::new(ProviderId::new("gemini"), "gemini-2.5-flash"),
                ComboTarget::new(ProviderId::new("mistral"), "mistral-small-latest"),
                ComboTarget::new(ProviderId::new("alpha"), "m"),
            ],
        )
    }

    #[test]
    fn a_free_only_combo_keeps_only_the_verified_free_leg() {
        let mut combo = gated_combo();
        combo.free_only = true;
        // The bench is gated too: a paid pool entry must not fail over in.
        combo.pool = vec![ComboTarget::new(
            ProviderId::new("mistral"),
            "mistral-small-latest",
        )];
        assert_eq!(
            combo_gate(&combo),
            RouteGate {
                privacy: ar_registry::free::PrivacyTier::FreeOpen,
                cost: CostCeiling::Zero,
            }
        );
        let state = gated_state(combo);
        let combo = state.config.combo("gated").expect("combo exists").clone();
        let chain = chain(&state, &combo, None, "gated");
        let providers: Vec<&str> = chain.iter().map(|t| t.provider.as_str()).collect();
        assert_eq!(
            providers,
            ["gemini"],
            "paid (mistral, D10) and unknown-cost (alpha) legs must not survive a $0 gate, pool included: {providers:?}"
        );
    }

    #[test]
    fn a_free_only_combo_with_no_free_leg_answers_an_empty_chain() {
        let mut combo = gated_combo();
        combo.free_only = true;
        // Drop the one free target: what remains is paid + unknown only.
        combo.targets = vec![
            ComboTarget::new(ProviderId::new("mistral"), "mistral-small-latest"),
            ComboTarget::new(ProviderId::new("alpha"), "m"),
        ];
        let state = gated_state(combo);
        let combo = state.config.combo("gated").expect("combo exists").clone();
        assert!(
            chain(&state, &combo, None, "gated").is_empty(),
            "an exhausted $0 gate is the explicit empty chain — the attempt loop's 503 — never a paid fallback"
        );
    }

    #[test]
    fn a_zdr_combo_admits_nothing_until_a_provider_declares_zero_training() {
        let mut combo = gated_combo();
        combo.privacy_tier = Some(ar_registry::free::PrivacyTier::Zdr);
        let state = gated_state(combo);
        let combo = state.config.combo("gated").expect("combo exists").clone();
        assert!(
            chain(&state, &combo, None, "gated").is_empty(),
            "no shipped provider declares dataPolicy zero_training, so the zdr lane is honestly empty"
        );
    }

    #[test]
    fn an_ungated_combo_routes_paid_and_unknown_legs_as_before() {
        let state = gated_state(gated_combo());
        let combo = state.config.combo("gated").expect("combo exists").clone();
        let chain = chain(&state, &combo, None, "gated");
        let providers: Vec<&str> = chain.iter().map(|t| t.provider.as_str()).collect();
        assert_eq!(
            providers,
            ["gemini", "mistral", "alpha"],
            "RouteGate::open must be a no-op: {providers:?}"
        );
    }
}

#[cfg(test)]
mod lane_tests {
    use super::{hold_lease, lane_refusal};
    use ar_keys::{Admission, AdmitError, Lane, LaneSpec};
    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::response::Response;

    fn controller() -> Admission {
        Admission::new(
            [LaneSpec::INTERACTIVE, LaneSpec::BATCH, LaneSpec::HEAVY],
            u32::MAX,
        )
        .expect("the standard lanes build")
    }

    #[tokio::test]
    async fn hold_lease_should_hold_the_permit_while_the_body_lives() {
        let lanes = controller();
        let lease = lanes
            .acquire(Lane::Interactive, "k")
            .await
            .expect("a free lane admits");
        let resp = hold_lease(Response::new(Body::from("x")), Some(lease));
        assert_eq!(lanes.in_flight(Lane::Interactive), 1);
        drop(resp);
    }

    #[tokio::test]
    async fn hold_lease_should_release_the_permit_when_the_body_is_dropped() {
        let lanes = controller();
        let lease = lanes
            .acquire(Lane::Interactive, "k")
            .await
            .expect("a free lane admits");
        let resp = hold_lease(Response::new(Body::from("x")), Some(lease));
        drop(resp);
        assert_eq!(lanes.in_flight(Lane::Interactive), 0);
    }

    #[test]
    fn lane_refusal_should_answer_429_with_the_window_when_the_lane_is_busy() {
        let refused = AdmitError::Busy {
            lane: Lane::Interactive,
            retry_after: 7,
        };
        let resp = lane_refusal(&refused);
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[test]
    fn lane_refusal_should_send_the_window_as_retry_after_when_the_lane_is_busy() {
        let refused = AdmitError::Busy {
            lane: Lane::Interactive,
            retry_after: 7,
        };
        let resp = lane_refusal(&refused);
        assert_eq!(resp.headers()["retry-after"], "7");
    }

    #[test]
    fn lane_refusal_should_answer_503_when_the_gateway_is_shutting_down() {
        let resp = lane_refusal(&AdmitError::Shutdown);
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// The pre-dispatch gate, proved at the point that matters: a head target
    /// already known dead must not lead the chain.
    ///
    /// This is the `kilocode` shape from the audit — the provider at the head
    /// of `quick-stack` whose every credential answers 401, so the router was
    /// refusing requests at the head before any round trip. Before this gate
    /// was wired, `priority` put the dead target first and the attempt loop
    /// discovered what `Resilience` already knew.
    ///
    /// The retirement is per `(provider, model)`, so the proof has to show two
    /// things together: the retired head is skipped, and a **sibling model on
    /// the same provider is not** — because a dead credential must not strand a
    /// model that credential never served. That second half is what keeps this
    /// from being a provider-wide blacklist in disguise.
    ///
    /// `retire_model` rather than a timed lock, so the test does not depend on
    /// a cooldown elapsing at the right moment.
    #[test]
    fn a_retired_head_is_skipped_and_its_sibling_model_is_not() {
        use crate::app::Components;
        use crate::config::{ComboTarget, ServerConfig};
        use crate::routes::order;
        use ar_route::{ProviderId, RouteGate, Strategy};
        let mut config = ServerConfig::single(
            0,
            Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("kilocode"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("nemotron"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("kilocode"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("kimi"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("nvidia"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("step"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "quick-stack",
            Strategy::Priority,
            vec![
                ComboTarget::new(ProviderId::new("kilocode"), "nemotron"),
                ComboTarget::new(ProviderId::new("kilocode"), "kimi"),
                ComboTarget::new(ProviderId::new("nvidia"), "step"),
            ],
        )];
        let state = Components {
            ..Components::unconfigured(config)
        }
        .into_state();
        let combo = state
            .config
            .combo("quick-stack")
            .expect("combo exists")
            .clone();

        // Retire `kilocode:nemotron` only.
        state.resilience.retire_model("kilocode", "nemotron");

        let cands = state.config.candidates(Some(&combo));
        let chain = order(&state, combo.strategy, cands, None, "nemotron", RouteGate::open());
        let models: Vec<&str> = chain.iter().map(|t| t.model.as_ref()).collect();
        assert!(
            !models.contains(&"nemotron"),
            "a retired head must not lead the chain: {models:?}"
        );
        assert_eq!(
            chain.first().map(|t| t.model.as_ref()),
            Some("kimi"),
            "the sibling model on a different failure domain must lead instead: {models:?}"
        );
    }

    #[test]
    fn an_open_breaker_is_skipped_and_the_rest_of_the_chain_is_not() {
        use crate::app::Components;
        use crate::config::{ComboTarget, ServerConfig};
        use crate::routes::order;
        use ar_route::{BreakerClass, ProviderId, RouteGate, Strategy};
        let mut config = ServerConfig::single(
            0,
            Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ProviderId::new("kilocode"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("nemotron"),
                crate::exec::ProviderConfig::new(
                    ProviderId::new("nvidia"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("step"),
            ],
        );
        config.combos = vec![crate::config::RouteCombo::new(
            "quick-stack",
            Strategy::Priority,
            vec![
                ComboTarget::new(ProviderId::new("kilocode"), "nemotron"),
                ComboTarget::new(ProviderId::new("nvidia"), "step"),
            ],
        )];
        let state = Components {
            ..Components::unconfigured(config)
        }
        .into_state();
        let combo = state
            .config
            .combo("quick-stack")
            .expect("combo exists")
            .clone();

        // Twelve consecutive failures is the key class's threshold, so the
        // breaker opens without this test waiting on a window.
        for _ in 0..BreakerClass::Key.threshold() {
            state
                .resilience
                .record_provider_failure("kilocode", BreakerClass::Key);
        }

        let cands = state.config.candidates(Some(&combo));
        let chain = order(&state, combo.strategy, cands, None, "nemotron", RouteGate::open());
        let providers: Vec<&str> = chain.iter().map(|t| t.provider.as_str()).collect();
        assert!(
            !providers.contains(&"kilocode"),
            "a provider behind an open breaker must not lead the chain: {providers:?}"
        );
        assert_eq!(
            chain.first().map(|t| t.provider.as_str()),
            Some("nvidia"),
            "the healthy provider must lead instead: {providers:?}"
        );
    }

    #[test]
    fn cache_optimized_leads_with_the_provider_that_holds_the_prefix() {
        use crate::app::Components;
        use crate::config::ServerConfig;
        use crate::routes::order;
        use ar_route::{ProviderId, RouteGate, Strategy};
        let config = || {
            ServerConfig::single(
                0,
                Strategy::CacheOptimized,
                vec![
                    crate::exec::ProviderConfig::new(
                        ProviderId::new("alpha"),
                        "http://127.0.0.1:1/v1",
                        "k",
                    )
                    .with_model("m"),
                    crate::exec::ProviderConfig::new(
                        ProviderId::new("beta"),
                        "http://127.0.0.1:1/v1",
                        "k",
                    )
                    .with_model("m"),
                    crate::exec::ProviderConfig::new(
                        ProviderId::new("gamma"),
                        "http://127.0.0.1:1/v1",
                        "k",
                    )
                    .with_model("m"),
                ],
            )
        };
        let head = |state: &crate::app::AppState, session: Option<&str>| {
            let cands = state.config.candidates(None);
            let chain = order(state, Strategy::CacheOptimized, cands, session, "m", RouteGate::open());
            chain
                .first()
                .map(|t| t.provider.as_str().to_owned())
                .expect("a non-empty candidate list orders into a non-empty chain")
        };

        // No recorded count: the strategy falls back to the affinity key, which
        // ignores the prefix entirely. Whatever it picks is recorded so the
        // next assertion is known not to be vacuous.
        let cold = Components {
            ..Components::unconfigured(config())
        }
        .into_state();
        let fallback = head(&cold, Some("sess-warm"));
        assert_ne!(
            fallback, "beta",
            "the affinity fallback happens to pick the warm target, which would make the next assertion vacuous — pick a different warm provider"
        );

        // The row the response path writes, stamped straight onto the table.
        let warm = Components {
            ..Components::unconfigured(config())
        }
        .into_state();
        warm.prefixes
            .record("sess-warm", &ProviderId::new("beta"), "m", 9_000);
        assert_eq!(
            head(&warm, Some("sess-warm")),
            "beta",
            "the target that already holds this session's prefix must lead: the whole point of `cache-optimized`"
        );

        // Another session is a different conversation: the row is session-keyed,
        // so a stranger must not be routed by this session's cache.
        assert_eq!(head(&warm, Some("sess-other")), fallback);
    }

    #[test]
    fn the_cached_prefix_is_read_in_both_dialect_spellings() {
        use crate::routes::cached_prefix_of;
        use serde_json::json;
        // Anthropic's flat count, which the stream scanner keeps.
        assert_eq!(
            cached_prefix_of(&json!({"cache_read_input_tokens": 4_096})),
            4_096
        );
        // OpenAI's nested figure.
        assert_eq!(
            cached_prefix_of(&json!({"prompt_tokens_details": {"cached_tokens": 512}})),
            512
        );
        // A reply that cached nothing carries no number, and that is the
        // absence of a signal rather than a zero.
        assert_eq!(
            cached_prefix_of(&json!({"prompt_tokens": 7, "completion_tokens": 3})),
            0
        );
        // Both present: the larger is the cached prefix, not their sum.
        assert_eq!(
            cached_prefix_of(
                &json!({"cache_read_input_tokens": 4_096, "prompt_tokens_details": {"cached_tokens": 32}})
            ),
            4_096
        );
    }

    // --- EXEC-01 INV-5: `x-ar-session` is bounded ---------------------

    use super::{SESSION_HEADER, session_header};
    use axum::http::HeaderMap;

    /// One `x-ar-session` header through [`session_header`].
    fn session_of(value: &str) -> (Option<String>, bool) {
        let mut headers = HeaderMap::new();
        headers.insert(SESSION_HEADER, value.parse().expect("header value"));
        let (session, rejected) = session_header(&headers, 128);
        (
            session.map(|s| s.to_string()),
            rejected,
        )
    }

    #[test]
    fn session_header_accepts_a_printable_ascii_id_at_the_bound() {
        let id = "a".repeat(128);
        let (session, rejected) = session_of(&id);
        assert_eq!(session.as_deref(), Some(id.as_str()));
        assert!(!rejected);
    }

    #[test]
    fn session_header_drops_an_overlong_id_without_a_400() {
        // 129 bytes: one over the bound. The session is a routing hint, so the
        // request is served as if the header were absent — with the decision
        // header free to note the drop.
        let id = "a".repeat(129);
        let (session, rejected) = session_of(&id);
        assert_eq!(session, None);
        assert!(rejected);
    }

    #[test]
    fn session_header_drops_control_and_non_ascii_bytes() {
        // `\n` cannot appear in a header value at all, so the invalid shapes a
        // client can actually send are space, tab, and obs-text UTF-8.
        for bad in ["has space", "tab\there", "caf\u{e9}", "snowman\u{2603}"] {
            let (session, rejected) = session_of(bad);
            assert_eq!(session, None, "{bad:?} must be dropped");
            assert!(rejected, "{bad:?} must be noted as rejected");
        }
    }

    #[test]
    fn session_header_treats_absent_and_empty_as_no_session() {
        assert_eq!(session_of(""), (None, false));
        let (session, rejected) = session_header(&HeaderMap::new(), 128);
        assert_eq!(session, None);
        assert!(!rejected);
    }

}
