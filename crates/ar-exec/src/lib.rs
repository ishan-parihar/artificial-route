//! Upstream dispatch for Artificial Route.
//!
//! One executor, one job: take a canonical chat, POST it to a provider, and hand
//! back a live response stream. `post_chat` and `post` are the two entry points,
//! and [`render_request`] is the wire gate both of them share.
//!
//! Ports OmniRoute's `executors/default.ts` +
//! `base/{headers,mergeAbortSignals}` + `default/urlNormalizers` and drops the
//! other 158 executors (bedrock SigV4, vertex, claude-web, codex OAuth) as
//! `docs/02` directs.
//!
//! The OpenAI wire is the default and stays a byte-preserving passthrough,
//! apart from the router's own `stream_options.include_usage` ask on a
//! streaming chat request; the other seven wires are rendered from the same
//! canonical chat by `ar-translate`'s outbound mappers. [`render_request`] is
//! the single place that gate lives, and [`outbound_wire`] is the single
//! mapping from a registry label to a renderer.
//!
//! # Response direction
//!
//! The response path is a byte-relay: `ar-server` hands the client's bytes
//! straight through whatever the provider framed them in, so a Claude-dialect
//! client sees Gemini SSE when the router picked a Gemini provider. What exists
//! for that job: `ar-translate`'s two non-streaming *inbound*-facing envelopes
//! ([`ar_translate::to_anthropic_response`],
//! [`ar_translate::to_responses_response`]), and
//! `ar_translate::missing_pairs` naming every remaining re-framing cell with the
//! reason it is still missing. The one upstream-specific response shape this
//! crate owns is the Cline gateway's envelope ([`unwrap_cline`]): the gateway
//! answers every provider behind it in its own skin, so the adapter lives
//! beside the wire gate rather than in each caller that dials one.
//!
//! # Why `reqwest` and not `ar-pool`
//!
//! `docs/03` assigns `ar-pool` (a vendored hyper client) to the HTTP server
//! side. Adding it here too would be a second connection pool for the same
//! process, and `reqwest` already pools, negotiates H2 via ALPN and speaks
//! rustls. One pool per role.
//!
//! # Cancellation
//!
//! OmniRoute merges a caller abort signal with a response-start timeout
//! (`base/mergeAbortSignals.ts`). The port does the same job with an inline
//! `tokio::select!` instead of a merged `AbortSignal`: the two selects are
//! short-lived, so there is no listener to leak and no spawned watcher task to
//! keep alive after the response arrives. Aborting during the body phase drops
//! the `reqwest::Response`, which closes or releases the connection.
//!
//! # OAuth
//!
//! [`oauth`] adds the token lifecycle on top of this core: token injection,
//! refresh on expiry, one rotation retry on 401, and a per-connection mutex so a
//! concurrent burst cannot present the same refresh token twice. It is a P5 item
//! per `docs/02`.
//!
//! The browser-login half of [`oauth`] *obtains* the access token the connection
//! executor consumes: PKCE authorization-code, with the redirect read out of the
//! address bar by a person (or an MCP host) and pasted back. No browser is
//! driven, and no endpoint is guessed.
//!
//! ```
//! # use ar_config::Secret;
//! # use ar_exec::ArExec;
//! # use ar_registry::{AuthClass, ProviderDef, WireFormat};
//! # use ar_translate::CanonicalChat;
//! # use tokio_util::sync::CancellationToken;
//! let exec = ArExec::new().unwrap();
//! let provider = ProviderDef {
//!     base_url: "https://api.openai.com/v1".into(),
//!     endpoint: None,
//!     wire_format: WireFormat::Openai,
//!     auth: AuthClass::ApiKey,
//!     env_hint: "OPENAI_API_KEY".into(),
//!     models: vec![],
//!     prices: Default::default(),
//!     executor: "default".into(),
//!     auth_kind: "api_key".into(),
//!     flat_rate: false,
//!     headers: Default::default(),
//! };
//! let chat = CanonicalChat {
//!     model: "gpt-5.4".into(),
//!     messages: vec![],
//!     temperature: None,
//!     max_tokens: None,
//!     stream: true,
//!     tools: vec![],
//!     tool_choice: None,
//!     reasoning_effort: None,
//! };
//! let abort = CancellationToken::new();
//! // Not awaited: a doctest must not perform network I/O.
//! let _ = exec.post_chat(&chat, &provider, &Secret::new("sk-x".into()), &abort);
//! ```
#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use ar_config::{OpenAiChatCapabilities, OpenAiChatShape, OpenAiOptionalParameter, Secret};
use ar_registry::{AuthClass, ProviderDef, WireFormat};
use ar_translate::{CanonicalChat, OutboundWire, render_for_wire};
use async_stream::stream;
use bytes::Bytes;
use futures::Stream;
use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;

use crate::oauth::TerminalReport;

pub use crate::media::{MediaBody, MediaEndpoint, MediaResponse};

mod bedrock;
mod gitlab;
mod grok;
pub mod media;
/// The OAuth taxonomy, its single terminal-status list, and the
/// grant-and-rotate executor. `Origin::Client` is the only origin a live
/// dispatch uses; `Origin::Probe` exists so a future health path cannot renew a
/// rotating token by accident (audit R4).
///
/// `DOCS` note: OAuth is a P5 item in `docs/02-port-from-omniroute.md` ("skip …
/// codex OAuth until P5"), and browser-session login stays out of scope
/// entirely — this module consumes an already-obtained access token.
pub mod oauth;
pub mod sse;
pub mod url;

// The OAuth surface `ar-server` composes: the executor, the connection TypeState
// and its refresh seam, plus the taxonomy `ar doctor` reports from. Re-exported
// because every consumer needs more than one of these, and a path-per-item import
// list is a second place to forget an item.
pub use crate::oauth::{
    AuthorizeRequest, CallbackListener, Connected, Connection, HttpRefresher, LoginError,
    OAuthKind, OAuthToken, Origin, Refresher, RotationPool, Session, TERMINAL_REFRESH_STATUS,
    Unconnected, authorize_url, exchange_code, new_authorize_request, parse_callback_url,
    terminal_check_constraint,
};

// `into_sse` yields `SseEvent`, and `ExecError::Sse` wraps `SseError`, so both
// belong on the crate root too — not only under `ar_exec::sse`.
pub use crate::sse::{DEFAULT_FRAME_CAP, SseDecoder, SseError, SseEvent};

/// OmniRoute's `FETCH_TIMEOUT_MS` default.
const BASE_START_TIMEOUT: Duration = Duration::from_secs(600);

/// The longest silence allowed on an upstream body between two chunks, once
/// headers have landed. A ceiling for a stalled connection, not a bound on a
/// healthy stream: a slow stream that keeps sending is never cut by it.
///
/// 120s proved too short for reasoning models that pause mid-body while they
/// think (nvidia `z-ai/glm-5.3` and `stepfun-ai/step-5-preview` were cut 109
/// times in three days on the live gateway, every cut at exactly this bound,
/// docs/42). The value is still the default so a server that never says
/// otherwise behaves as before; [`AR_IDLE_BODY_TIMEOUT_SECS`] raises it.
const IDLE_BODY_TIMEOUT: Duration = Duration::from_secs(120);

/// Environment variable overriding [`IDLE_BODY_TIMEOUT`], in seconds.
///
/// One number, not the per-model table `AR_STREAM_TIMEOUT_SECS` carries: the
/// idle ceiling guards a *connection* (a socket that went silent), and the
/// socket a stalled request sits on belongs to whichever model the router
/// picked, decided after the chain failed over — a per-model entry could not
/// name that in advance. A model that needs longer mid-body pauses gets the
/// raised global, which is what an operator means when they say "these
/// reasoning models think for minutes".
pub const IDLE_BODY_TIMEOUT_VAR: &str = "AR_IDLE_BODY_TIMEOUT_SECS";

/// Reads [`IDLE_BODY_TIMEOUT_VAR`], falling back to [`IDLE_BODY_TIMEOUT`].
///
/// A value that is not a positive number of whole seconds is dropped with a
/// warning on stderr and the default kept: the same policy
/// `with_timeouts_from_env` applies to a bad deadline, because one typo must
/// not take down a server that was routing fine.
fn idle_body_timeout_from_env() -> Duration {
    let Some(raw) = std::env::var(IDLE_BODY_TIMEOUT_VAR)
        .ok()
        .filter(|v| !v.is_empty())
    else {
        return IDLE_BODY_TIMEOUT;
    };
    match raw.trim().parse::<u64>() {
        Ok(secs) if secs > 0 => Duration::from_secs(secs),
        _ => {
            eprintln!(
                "ar: {IDLE_BODY_TIMEOUT_VAR} ignored — keeping the {}s idle-body ceiling ({raw:?})",
                IDLE_BODY_TIMEOUT.as_secs()
            );
            IDLE_BODY_TIMEOUT
        }
    }
}

/// Environment variable capping the *total* life of an upstream body once its
/// headers have landed, in seconds.
///
/// [`IDLE_BODY_TIMEOUT_VAR`] bounds the silence between two chunks; it cannot
/// see a stream that keeps producing bytes forever. A reasoning model caught
/// in a non-terminating generation does exactly that — chunks arrive steadily,
/// the idle ceiling never fires, and the request holds its slot until the
/// client gives up (observed live: inkling-2-small streaming ~1 MB over 420s
/// with no end). This ceiling bounds elapsed time instead, so a runaway
/// generation is cut the same way a stalled one is.
///
/// `None` — the default — means unbounded, which is every behaviour that
/// predates the variable: a healthy long stream is never cut by a number the
/// operator did not choose. Like the idle ceiling it is one global number
/// rather than the per-model table `AR_STREAM_TIMEOUT_SECS` carries: the cap
/// guards a *connection*, and which target the router picked is decided after
/// the chain failed over.
pub const STREAM_MAX_DURATION_VAR: &str = "AR_STREAM_MAX_DURATION_SECS";

/// Reads [`STREAM_MAX_DURATION_VAR`]: `Some(seconds)` when set to a positive
/// number, `None` when unset, zero, or unparseable.
///
/// A bad value disables the cap with a warning rather than refusing the
/// config — the same policy `idle_body_timeout_from_env` applies, because one
/// typo must not take down a server that was routing fine, and "no cap" is
/// the documented pre-change behaviour.
fn stream_max_duration_from_env() -> Option<Duration> {
    let raw = std::env::var(STREAM_MAX_DURATION_VAR)
        .ok()
        .filter(|v| !v.is_empty())?;
    match raw.trim().parse::<u64>() {
        Ok(secs) if secs > 0 => Some(Duration::from_secs(secs)),
        _ => {
            eprintln!("ar: {STREAM_MAX_DURATION_VAR} ignored — no total stream cap ({raw:?})");
            None
        }
    }
}

/// OmniRoute's `DEFAULT_FETCH_START_TIMEOUT_CAP_MS`: a streaming request may not
/// take longer than this to produce its first byte, even when the provider
/// configures a longer budget. Providers that buffer whole generations behind a
/// gateway override it (`fetchStartTimeoutCapMs` in the TS registry).
///
/// Public because a provider's own measured time-to-first-byte is the fact
/// that decides whether this cap is the right one for it, and the operator
/// reads this number to set the override.
pub const STREAM_START_TIMEOUT_CAP: Duration = Duration::from_secs(110);

/// The same ceiling under its public name, for callers that configure it.
///
/// `ar-config` carries the operator's number and `ar-exec` spends it, and the
/// two crates cannot depend on each other in both directions, so the value
/// crosses as a plain `Duration` rather than as a shared type.
pub const DEFAULT_STREAM_START_TIMEOUT_CAP: Duration = STREAM_START_TIMEOUT_CAP;

/// Ceiling on how much of a non-2xx body is read before giving up.
///
/// An upstream error page can be megabytes of HTML; 8 KiB carries a JSON error
/// and keeps the failure path inside the RAM budget.
const ERROR_BODY_CAP: usize = 8 * 1024;

/// Longest error message surfaced to the client, matching OmniRoute's
/// 200-character truncation (`nonStreamingProviderLeg.ts`).
const ERROR_MESSAGE_CHARS: usize = 200;

/// Ceiling on an honoured `Retry-After`, matching OmniRoute's `MAX_RETRY_MS`.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Ceiling on how much of a *failure* body a caller that wants to classify it
/// gets back from [`ChatStream::into_failure`].
///
/// Distinct from the 200-character message cap below, which bounds what this
/// crate renders for a caller that only wants a human-readable reason. A router
/// has to *scan* the body (OpenAI 400 stop rows live in the first 2 KiB), so it
/// needs more than a summary and needs a bound of its own.
pub const FAILURE_BODY_CAP: usize = 64 * 1024;

/// Compile-time ceiling on the state one in-flight stream keeps.
///
/// `docs/03` asks for an `AssertSize<4K>`-style budget so per-request memory is
/// provable rather than hoped for. It is applied here to the *concrete* types on
/// the request path -- see [`STREAM_STATE_ASSERTS`] for why that distinction
/// matters.
const STREAM_STATE_CAP: usize = 4 * 1024;

/// Enforced compile-time bounds on the per-request state.
///
/// Only concrete types can be asserted: an `async fn`'s future type is
/// unnameable, and both candidate spellings of the generic guard are silently
/// unchecked on this toolchain (`const { assert!(size_of::<T>() <= MAX) }` in a
/// generic body never trips, and the `[(); MAX] = [(); size_of::<T>()]` array
/// trick fails unconditionally with "constant expression depends on a generic
/// parameter"). Asserting the named state is the part that can actually be
/// proved, and it is the part that shows up in a heap profile.
///
/// Measured: `ArExec` 8B, `ChatStream` 160B, `ExecError` 48B, `HeaderMap` 96B.
/// The real per-stream cost is the SSE buffer, which [`sse::DEFAULT_FRAME_CAP`]
/// bounds rather than this.
const _: () = {
    assert!(
        size_of::<ArExec>() <= STREAM_STATE_CAP,
        "ArExec exceeds the per-stream state budget"
    );
    assert!(
        size_of::<ChatStream>() <= STREAM_STATE_CAP,
        "ChatStream exceeds the per-stream state budget"
    );
    assert!(
        size_of::<ExecError>() <= STREAM_STATE_CAP,
        "ExecError exceeds the per-stream state budget"
    );
    assert!(
        size_of::<reqwest::header::HeaderMap>() <= STREAM_STATE_CAP,
        "request headers exceed the per-stream state budget"
    );
};

/// Why an upstream call failed.
#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// The provider speaks a dialect this build cannot render a canonical body
    /// into.
    #[error("provider wire format {0:?} has no renderer in this build")]
    UnsupportedWire(WireFormat),
    /// The caller aborted before the response headers arrived.
    #[error("upstream call aborted by caller")]
    Aborted,
    /// No first byte within the start budget.
    #[error("upstream produced no headers within {0:?}")]
    StartTimeout(Duration),
    /// The upstream replied with a non-2xx status.
    #[error("upstream {status}: {message}")]
    Upstream {
        /// HTTP status the upstream returned.
        status: u16,
        /// Best-effort message extracted from the body.
        message: String,
        /// `Retry-After` as the upstream expressed it, when present and valid.
        retry_after: Option<Duration>,
    },
    /// The transport failed (DNS, TLS, connect, reset).
    #[error("upstream transport failure: {0}")]
    Transport(String),
    /// The media guard rejected the request before any dispatch.
    ///
    /// The message is flattened because the guard's own wording is the useful
    /// one and the variant exists only to reach the `?` operator; the typed
    /// error stays `ar_translate::MediaError` at the guard.
    #[error("{0}")]
    Media(String),
    /// The SSE stream could not be decoded.
    #[error(transparent)]
    Sse(#[from] SseError),
    /// The request carries content this provider's dialect cannot express: tool
    /// declarations or media parts. Refused rather than sent without them, so a
    /// client that expects a tool call or an image is not answered as if none
    /// were wanted.
    #[error("provider wire format {0:?} cannot carry {1}")]
    UnsupportedContent(WireFormat, &'static str),
    /// A Bedrock event-stream frame was malformed: a bad length, a checksum that
    /// does not match, or a header block that overruns its frame.
    #[error("bedrock event stream: {0}")]
    EventStream(String),
    /// The canonical request could not be encoded.
    #[error("cannot encode canonical request: {0}")]
    Encode(#[from] serde_json::Error),
    /// The canonical body parsed but has no top-level `"model"` to rewrite,
    /// because it is not a JSON object.
    #[error("canonical body is not a JSON object")]
    NotAnObject,
    /// An OAuth session reached a terminal state: the refresh token is gone,
    /// revoked, or the provider says the account is closed.
    ///
    /// A distinct variant rather than [`Self::Upstream`] because the status is
    /// the *refresh endpoint's*, not the dispatch's, and because `ar-server` has
    /// to convert it into a 401 carrying [`TerminalReport::client_body`] — a
    /// visible terminal for the account, where the transport path would report a
    /// bare 502 and send the operator to the wrong dashboard (R2).
    #[error("oauth session is terminal: {0}")]
    OAuthTerminal(TerminalReport),
}

/// Pooled upstream client.
///
/// Cheap to share: one `reqwest::Client` holds the connection pool, which is the
/// entire reason to hold this value at all. Constructing one per request would
/// defeat pooling.
#[derive(Debug, Clone)]
pub struct ArExec {
    client: reqwest::Client,
    /// The mid-body idle ceiling this executor's streams are cut at. Read once
    /// at construction from [`IDLE_BODY_TIMEOUT_VAR`] so the env is not parsed
    /// per request; see [`IDLE_BODY_TIMEOUT`].
    idle_body_timeout: Duration,
    /// The total-life ceiling for a streamed body, when the operator set
    /// [`STREAM_MAX_DURATION_VAR`]. `None` leaves a healthy stream unbounded,
    /// which is the pre-change behaviour.
    stream_max_duration: Option<Duration>,
}

impl ArExec {
    /// Builds a client with pooling and HTTP/2 enabled.
    ///
    /// Pool sizing is deliberately left at reqwest's defaults rather than
    /// tuned: `docs/00` budgets one concurrent stream, and the 300+ providers
    /// disagree about a useful idle pool. Revisit under measured load.
    ///
    /// # Errors
    ///
    /// Returns [`ExecError::Transport`] if the TLS backend fails to initialise.
    pub fn new() -> Result<Self, ExecError> {
        let client = reqwest::Client::builder()
            .http2_adaptive_window(true)
            .pool_max_idle_per_host(8)
            .build()
            .map_err(|e| ExecError::Transport(e.to_string()))?;
        Ok(Self {
            client,
            idle_body_timeout: idle_body_timeout_from_env(),
            stream_max_duration: stream_max_duration_from_env(),
        })
    }

    /// The pooled client, for a component that has to reuse the *same* pool.
    ///
    /// [`crate::oauth::HttpRefresher`] takes one rather than building its own:
    /// the module docs above make "one pool per role" the rule, and a second
    /// `reqwest::Client` for token refreshes would be a second pool for the same
    /// process. Cloning is cheap — the client is an `Arc` over its pool.
    #[must_use]
    pub fn client(&self) -> reqwest::Client {
        self.client.clone()
    }

    /// POSTs `chat` to `provider` and returns the response stream.
    ///
    /// `abort` propagates to both phases: while waiting for headers, and again
    /// while the body is read by [`ChatStream::into_sse`].
    ///
    /// # Errors
    ///
    /// [`ExecError::UnsupportedWire`] for a provider on a wire this build cannot
    /// render, plus transport, abort, timeout and non-2xx failures. A non-2xx
    /// reply is an error rather than a stream, because its body is a JSON error
    /// object, not SSE.
    pub async fn post_chat(
        &self,
        chat: &CanonicalChat,
        provider: &ProviderDef,
        api_key: &Secret,
        abort: &CancellationToken,
    ) -> Result<ChatStream, ExecError> {
        let dispatch = Dispatch {
            base_url: &provider.base_url,
            endpoint: provider.endpoint.as_deref(),
            wire_format: provider.wire_format,
            api_key: api_key.expose(),
            upstream_model: &chat.model,
            stream: chat.stream,
            headers: &provider.headers,
            openai_chat_capabilities: None,
            stream_start_timeout: None,
            remaining_budget: None,
        };
        let encoded = serde_json::to_vec(chat)?;
        let start = self.post(&dispatch, &encoded, abort).await?;
        if !start.status().is_success() {
            let retry_after = start.retry_after();
            return Err(upstream_error(start.into_response(), retry_after).await);
        }
        Ok(start)
    }

    /// The one execution core: render the wire, merge headers, POST, and hand
    /// back the live response whatever its status.
    ///
    /// Both consumers go through here — [`ArExec::post_chat`], which folds a
    /// non-2xx into [`ExecError::Upstream`], and `ar-server`'s `HttpExec`, which
    /// needs the raw status and body so its router can classify the verdict.
    /// Neither owns a second copy of the header merge, the start budget, the
    /// abort race or the model rewrite.
    ///
    /// `canonical` is already-canonical JSON *bytes*. `ar-server`'s router speaks
    /// `ar_route::CanonicalRequest`, whose body is serialised, so accepting bytes
    /// is what lets it use this core without a lossy parse through
    /// [`CanonicalChat`] first.
    ///
    /// # The wire gate, and where rendering happens
    ///
    /// The gate is per-provider rather than OpenAI-only: a provider whose registry
    /// entry names a wire this build can render is rendered into *that* wire by
    /// [`ArExec::render_request`]. Only [`WireFormat::Custom`] — and a dialect
    /// with no renderer — stays [`ExecError::UnsupportedWire`], because a
    /// wrong-wire POST is worse than a refusal.
    ///
    /// `upstream_model` is applied by the renderer for every wire *except* the
    /// OpenAI one, where the historical [`rewrite_model`] path is kept so the
    /// default wire stays byte-identical. Two paths, stated rather than hidden:
    /// on a `Custom`-wire body there is no `"model"` key to rewrite, and a
    /// dialect that carries the id on the URL has no key at all.
    ///
    /// # Errors
    ///
    /// [`ExecError::UnsupportedWire`] for a provider this build cannot speak,
    /// plus transport, abort, start-timeout, encode and not-an-object failures.
    /// **Not** for a non-2xx: an HTTP status is a verdict the caller has to see,
    /// not an executor failure.
    pub async fn post(
        &self,
        d: &Dispatch<'_>,
        canonical: &[u8],
        abort: &CancellationToken,
    ) -> Result<ChatStream, ExecError> {
        self.post_rendered(d, self.render_request(d, canonical)?, abort)
            .await
    }

    /// POSTs a body that has already been rendered into `d`'s wire.
    ///
    /// The tail of [`Self::post`], with the render step hoisted out so a caller
    /// that has to *see* the rendered bytes — to log them, count them, or fail
    /// before spending a connection — can render once and post those. Reusing
    /// `post` on an already-rendered body would render it a second time, which
    /// for every non-OpenAI wire means parsing a provider body as canonical.
    ///
    /// The bearer is still `d.api_key`, so this is not a way to skip the OAuth
    /// path: it takes a [`Dispatch`] and reads its credential like any other.
    ///
    /// # Errors
    ///
    /// Transport, abort and start-timeout failures. **Not** [`ExecError::UnsupportedWire`]:
    /// the gate already ran, in [`Self::render_request`].
    /// Rendered once per dispatch by `render_request` and written straight to the
    /// request body, so `&[u8]` in `Bytes` out rather than a typed struct: there
    /// is no second consumer for a struct to stay in sync with.
    pub async fn post_rendered(
        &self,
        d: &Dispatch<'_>,
        body: Bytes,
        abort: &CancellationToken,
    ) -> Result<ChatStream, ExecError> {
        // Bedrock's path depends on whether the reply streams (`converse` vs
        // `converse-stream`), which `dispatch_url` does not see, so it is chosen here.
        let url = match (d.wire_format, d.endpoint) {
            (WireFormat::Bedrock, None) => {
                bedrock::converse_url(d.base_url, d.upstream_model, d.stream)
            }
            _ => crate::url::dispatch_url(
                d.wire_format,
                d.base_url,
                d.upstream_model,
                d.endpoint,
                d.stream,
            ),
        };
        let start = await_start(
            self.client
                .post(url)
                .headers(build_headers(d.wire_format, d.api_key, d.stream, d.headers))
                .body(body),
            abort,
            start_timeout(d.stream, d.stream_start_timeout, d.remaining_budget),
        )
        .await?;

        Ok(ChatStream {
            retry_after: retry_after_of(start.headers()),
            response: start,
            abort: abort.clone(),
            idle_body_timeout: self.idle_body_timeout,
            stream_max_duration: self.stream_max_duration,
        })
    }

    /// Renders a canonical body into `d`'s wire.
    ///
    /// The single place the wire gate lives. Split from [`Self::post`] so
    /// `ar-server` can render a request for a dispatch it is about to hand to the
    /// OAuth path, and so a caller can assert the rendered bytes without a
    /// network round-trip.
    ///
    /// # Errors
    ///
    /// [`ExecError::UnsupportedWire`] for a wire with no renderer, or one of the
    /// encode errors when the canonical body is not a JSON object.
    pub fn render_request(&self, d: &Dispatch<'_>, canonical: &[u8]) -> Result<Bytes, ExecError> {
        let Some(wire) = outbound_wire(d.wire_format) else {
            return Err(ExecError::UnsupportedWire(d.wire_format));
        };
        // The OpenAI arm is the historical path, kept whole: same bytes, same
        // `rewrite_model` behaviour, no parse through `CanonicalChat`.
        if wire == OutboundWire::Openai {
            // Chat Completions spells the reasoning effort `reasoning_effort`;
            // `reasoning: {"effort": …}` is the Responses envelope, which
            // strict OpenAI-compatible upstreams reject outright (nvidia
            // answers 400 `Unsupported parameter(s): 'reasoning'`). A client
            // that sends the envelope — Codex does, `summary` and all — gets
            // its effort folded onto the field this wire actually reads, so
            // the upstream never sees the spelling it would refuse.
            let canonical = fold_reasoning_envelope(canonical);
            // Per-message reasoning fields are the second envelope strict
            // OpenAI-compatible upstreams reject: Mistral answers 422
            // `extra_forbidden` on `messages[N].reasoning_content` and Groq
            // 400s the same field, while DeepSeek/Z.ai/Kimi *require* it back
            // on multi-turn tool calls. The policy is keyed on the target's
            // base URL — see [`reasoning_message_policy_for_base_url`] — and
            // bodies without a `messages` array (the `/v1/decisions` shape)
            // return borrowed without a parse.
            // The declarative quirks table answers first — a providerQuirks.json
            // entry is the curated verdict and beats the URL-substring map
            // below, which remains the fallback for unconfigured targets.
            let policy = ar_registry::quirks::global()
                .reasoning_message_policy_for_base_url(d.base_url)
                .unwrap_or_else(|| reasoning_message_policy_for_base_url(d.base_url));
            let canonical = strip_message_reasoning(&canonical, policy);
            // The capability row is resolved once so the body render and the
            // usage injection read the same target's declaration: an operator
            // who omits `stream_options` for this model means it for both, and
            // the row that matched for the adapter is the row the injection
            // honours.
            let capabilities = d
                .openai_chat_capabilities
                .and_then(|rows| rows.get(d.upstream_model));
            let mut body = if let Some(capabilities) = capabilities {
                adapt_openai_chat(&canonical, d.upstream_model, capabilities)?
            } else {
                rewrite_model(&canonical, d.upstream_model)?
            };
            // A stream the router has not asked for usage in costs nothing on
            // the ledger: the OpenAI-compatible upstreams send the counts only
            // when the request carries `stream_options.include_usage`, so the
            // field is added on the way out rather than left to the caller's
            // client to remember. A non-streaming reply carries the same usage
            // object without the field, so only the stream arm is rewritten.
            if d.stream && !omits_parameter(capabilities, OpenAiOptionalParameter::StreamOptions) {
                body = include_usage(body)?;
            }
            return Ok(body);
        }
        // Every other wire is rendered from the typed canonical chat, so the
        // upstream receives a body in its own dialect rather than a renamed
        // OpenAI one. `upstream_model` is the model the provider is configured
        // with, so it replaces the caller's combo id before rendering.
        //
        // The body is read as a `Value` first, for two reasons: a malformed body
        // reports [`ExecError::Encode`] rather than the `NotAnObject` a
        // leading-brace sniff would give it, and a valid-JSON-non-object reports
        // the same `NotAnObject` the OpenAI arm's `rewrite_model` already does —
        // so a caller reading `ExecError` need not know which renderer ran.
        // `canonical` is the router's own bytes, so a double parse is not on any
        // hot path a request can fail.
        let value: serde_json::Value = serde_json::from_slice(canonical)?;
        if !value.is_object() {
            return Err(ExecError::NotAnObject);
        }
        let mut chat: CanonicalChat = serde_json::from_value(value)?;
        if wire == OutboundWire::Gitlab {
            if !chat.tools.is_empty() {
                return Err(ExecError::UnsupportedContent(
                    d.wire_format,
                    "tool declarations",
                ));
            }
            if chat.messages.iter().any(|m| !m.media.is_empty()) {
                return Err(ExecError::UnsupportedContent(d.wire_format, "media parts"));
            }
        }
        if !d.upstream_model.is_empty() {
            chat.model = d.upstream_model.to_owned();
        }
        Ok(Bytes::from(render_for_wire(&chat, wire)))
    }
}

/// Unwraps the Cline gateway's response envelope, if the body wears one.
///
/// The gateway answers OpenAI-shaped requests in its own skin:
/// `{"success": true, "data": {<completion>}}`. A client reading that skin
/// finds no `choices` and an accounting path reading it finds no `usage`, so
/// the envelope has to come off before either sees the body.
///
/// Returns `None` when the body is not an envelope — anything but a JSON
/// object with `success` and `data` passes through verbatim, so a gateway
/// that stops wrapping degrades to a relay rather than a refusal.
///
/// `Some(Ok(inner))` is the completion bytes, re-serialised from the parsed
/// value: whitespace-normalised, never re-framed, because the inner object is
/// the provider's own answer and its field order is not ours to edit.
/// `Some(Err(status))` is a `success: false` envelope: the gateway refused the
/// request and the caller must treat it as the failure it is, with this
/// status, rather than relaying a body shaped like an answer.
///
/// Non-streaming only. A stream's frames may each wear the skin — that path is
/// open until a gateway probe pins its shape, and relaying it unchanged is the
/// honest half of this function.
#[must_use]
pub fn unwrap_cline(body: &[u8]) -> Option<Result<Bytes, StatusCode>> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let envelope = value.as_object()?;
    let success = envelope.get("success")?.as_bool()?;
    if !success {
        return Some(Err(resolve_cline_failure_status(envelope)));
    }
    let data = envelope.get("data")?;
    if !data.is_object() {
        return None;
    }
    serde_json::to_vec(data).ok().map(Bytes::from).map(Ok)
}

/// The status a `success:false` cline envelope resolves to — shared by
/// [`unwrap_cline`] (the 2xx arm) and [`cline_failure_status`] (the non-2xx
/// arm, which is where cline actually delivers its upstream failures).
///
/// The gateway's refusal comes in two measured shapes (2026-12-19):
/// `{success:false, data:{error:{code}}}` for its own refusals, and
/// `{success:false, error:"…"}` when the *upstream* failed — the second
/// carries the provider's status as prose (`status 429:`) inside the
/// message, which is the only place it exists. Prefer the payload's own
/// numeric code when it is one, then the embedded status, else 502 —
/// the same projection `ar-route` applies to a 2xx body carrying an
/// error object.
fn resolve_cline_failure_status(
    envelope: &serde_json::Map<String, serde_json::Value>,
) -> StatusCode {
    cline_failure_status_inner(envelope).unwrap_or(StatusCode::BAD_GATEWAY)
}

/// The status a `success:false` envelope actually asserts, when it asserts
/// one — `data.error.code` first, then the upstream status embedded in the
/// error prose. `None` when the envelope names no status, which on the
/// non-2xx path means "keep what the socket said": a 404
/// model-not-supported must not be relabelled a 502.
fn cline_failure_status_inner(
    envelope: &serde_json::Map<String, serde_json::Value>,
) -> Option<StatusCode> {
    envelope
        .get("data")
        .and_then(|d| d.get("error"))
        .and_then(|e| e.get("code"))
        .and_then(serde_json::Value::as_u64)
        .filter(|code| (100..600).contains(code))
        .or_else(|| cline_embedded_status(envelope.get("error")))
        .map(|code| StatusCode::from_u16(code as u16).unwrap_or(StatusCode::BAD_GATEWAY))
}

/// The status a non-2xx cline failure body resolves to, when the body is a
/// `success:false` envelope that names one.
///
/// Cline's upstream failures arrive as HTTP 500 wearing the envelope, so they
/// never reach [`unwrap_cline`] — the executor's non-2xx arm drains the body
/// itself and asks this instead. `None` when the body is not a cline failure
/// envelope *or* when the envelope asserts no status: the caller keeps the
/// status the socket reported, which is more truthful than a guessed 502 —
/// a 404 model-not-supported stays a 404.
#[must_use]
pub fn cline_failure_status(body: &[u8]) -> Option<StatusCode> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let envelope = value.as_object()?;
    if envelope.get("success")?.as_bool()? {
        return None;
    }
    cline_failure_status_inner(envelope)
}

/// The upstream status a cline `success:false` envelope embeds in its error
/// text — `status 429:` prose first (the provider's own verdict), then the
/// `"code":429` an embedded OpenRouter error object carries. `None` when the
/// text names no status; the caller falls back rather than guesses.
fn cline_embedded_status(error: Option<&serde_json::Value>) -> Option<u64> {
    let raw = match error? {
        serde_json::Value::String(s) => s.as_str(),
        other => return cline_status_in(&other.to_string()),
    };
    cline_status_in(raw)
}

/// Scans `raw` for the first `status NNN` or `"code":NNN` in the HTTP range.
fn cline_status_in(raw: &str) -> Option<u64> {
    for needle in ["status ", "\\\"code\\\":", "\"code\":"] {
        let mut rest = raw;
        while let Some(at) = rest.find(needle) {
            let digits: String = rest[at + needle.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Ok(code) = digits.parse::<u64>()
                && (100..600).contains(&code)
            {
                return Some(code);
            }
            rest = &rest[at + needle.len()..];
        }
    }
    None
}

/// The `Retry-After` a cline failure envelope embeds as
/// `retry_after_seconds` — the upstream's own hint, which the gateway flattens
/// into the 500 it answers with. `None` when absent; the caller's header-derived
/// value wins when both exist.
#[must_use]
pub fn cline_retry_after(body: &[u8]) -> Option<Duration> {
    let raw = std::str::from_utf8(body).ok()?;
    let at = raw.find("retry_after_seconds")?;
    let digits: String = raw[at..]
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u64>().ok().map(Duration::from_secs)
}

/// Maps a registry wire onto the renderer this build has for it.
///
/// `None` means "no renderer", which is [`ExecError::UnsupportedWire`]. Exactly
/// one wire lands on `None`: [`WireFormat::Custom`], a provider-specific dialect
/// with no shared label and therefore no shape this build can transcribe.
/// Inventing one is exactly the failure the gate exists to prevent.
///
/// The other seven all render, including [`WireFormat::Antigravity`] — which
/// shares the Gemini body, because the reference registers one function under both
/// names.
///
/// The mapping is by [`WireFormat`] rather than by provider id on purpose: a
/// file-declared custom provider picks up its dialect from the same field a
/// catalogued one does, so a new endpoint needs no code change and no id
/// allowlist.
#[must_use]
pub const fn outbound_wire(format: WireFormat) -> Option<OutboundWire> {
    match format {
        WireFormat::Openai => Some(OutboundWire::Openai),
        WireFormat::Anthropic => Some(OutboundWire::Claude),
        WireFormat::OpenaiResponses => Some(OutboundWire::Responses),
        WireFormat::Gemini => Some(OutboundWire::Gemini),
        WireFormat::Antigravity => Some(OutboundWire::Antigravity),
        WireFormat::Cursor => Some(OutboundWire::Cursor),
        WireFormat::Clova => Some(OutboundWire::Clova),
        WireFormat::Kiro => Some(OutboundWire::Kiro),
        WireFormat::Bedrock => Some(OutboundWire::Bedrock),
        WireFormat::Gitlab => Some(OutboundWire::Gitlab),
        WireFormat::Custom => None,
    }
}

/// Everything one dispatch needs, borrowed from the caller's provider config.
///
/// `Copy`: an argument bundle, not a second source of truth. The provider's
/// routing signals (rank, price, weight, quota) stay in the caller's config
/// because this crate never reads them, and a field here that nothing reads is a
/// field that drifts.
#[derive(Clone, Copy, Debug)]
pub struct Dispatch<'a> {
    /// Upstream API root, trailing slashes allowed ([`chat_url`] trims them).
    pub base_url: &'a str,
    /// Endpoint this dispatch POSTs to, when the wire's own path is wrong for
    /// it: an absolute path joined onto [`Self::base_url`] or an absolute URL.
    /// `None` keeps the wire's path rule (see [`dispatch_url`]).
    pub endpoint: Option<&'a str>,
    /// The provider's wire dialect. Anything this build has no renderer for is
    /// [`ExecError::UnsupportedWire`] rather than a wrong-wire POST.
    pub wire_format: WireFormat,
    /// Bearer credential. Empty means no `Authorization` header.
    pub api_key: &'a str,
    /// Provider-local model name, or empty to send the caller's spelling as-is.
    pub upstream_model: &'a str,
    /// Whether the client asked for an SSE stream; selects `Accept`.
    pub stream: bool,
    /// Extra outbound headers from the provider definition, applied between
    /// `Content-Type` and the auth layer. Empty for every compiled-in entry.
    pub headers: &'a BTreeMap<String, String>,
    /// Optional model-scoped OpenAI chat capabilities supplied by file config.
    ///
    /// Only an exact provider-local model match is used. With no matching row,
    /// the historical byte-preserving model rewrite remains in force.
    pub openai_chat_capabilities: Option<&'a BTreeMap<String, OpenAiChatCapabilities>>,
    /// This provider's own streaming start budget, if it has one.
    ///
    /// `None` keeps the build-wide cap. A `Some` value can only raise it: the
    /// default is the floor every provider was measured to need, so a smaller
    /// number is a mistake rather than a tighter budget. It applies to a
    /// streamed dispatch only — a non-streamed one already has the full base
    /// budget, because a whole reply legitimately takes as long as it takes.
    pub stream_start_timeout: Option<Duration>,
    /// How much of the request's total budget is still unspent.
    ///
    /// The model deadline is enforced around the whole attempt loop, so an
    /// attempt that may wait longer than this leaves no time for the chain to
    /// fail over. The executor reads the remaining budget here and bounds the
    /// attempt's start timeout by it, so a slow first target cannot starve a
    /// healthy sibling.
    ///
    /// `None` means no deadline was declared, and the attempt keeps its
    /// provider's own budget.
    pub remaining_budget: Option<Duration>,
}

impl<'a> Dispatch<'a> {
    /// This dispatch's shape with its model replaced.
    ///
    /// The chain decides which model this attempt asks for, so the configured
    /// `upstream_model` — a property of the provider — is the wrong default on
    /// any path that walks a chain. Borrowing from `m` for `'b` keeps the shape
    /// valid only as long as the caller's target string, which is what the
    /// rewritten body needs anyway.
    #[must_use]
    pub fn with_upstream_model<'b>(self, m: &'b str) -> Dispatch<'b>
    where
        'a: 'b,
    {
        Dispatch {
            upstream_model: m,
            ..self
        }
    }

    /// This dispatch's shape with its bearer replaced.
    ///
    /// The OAuth path's only way to attach a token: `Connection::dispatch`
    /// receives the *unauthenticated* shape and swaps the bearer here, so there
    /// is no code path where a session could POST with the config's static key.
    /// `'b` is the borrow of the replacement credential, which is shorter than
    /// `'a` — a `Grant`'s token lives on the stack, not for `'a`.
    #[must_use]
    pub fn with_api_key<'b>(self, api_key: &'b str) -> Dispatch<'b>
    where
        'a: 'b,
    {
        Dispatch {
            base_url: self.base_url,
            endpoint: self.endpoint,
            wire_format: self.wire_format,
            api_key,
            upstream_model: self.upstream_model,
            stream: self.stream,
            headers: self.headers,
            openai_chat_capabilities: self.openai_chat_capabilities,
            stream_start_timeout: self.stream_start_timeout,
            remaining_budget: self.remaining_budget,
        }
    }
}

/// Folds the Responses-dialect `reasoning` object into the chat-completions
/// `reasoning_effort` field, and drops the envelope members this wire does
/// not read.
///
/// Chat Completions has one reasoning knob: a top-level `reasoning_effort`
/// string — OpenAI's own spelling, and what the reference sends on this wire
/// (`foldReasoningForOpenAIChat`). `reasoning: {"effort": …}` is the Responses
/// envelope; strict OpenAI-compatible upstreams reject the parameter itself
/// (nvidia: 400 `Unsupported parameter(s): 'reasoning'`; one nvidia model
/// answers a bogus 422), so a client that still sends it — Codex does, with
/// `summary` beside `effort` — would fail every target that does not grok the
/// envelope.
///
/// The fold keeps an explicit `reasoning_effort` ahead of `reasoning.effort`,
/// the precedence the reference's effort readers use. `effort` and `summary`
/// leave the envelope (`summary` asks for a reasoning trace the reply path
/// does not render); any other member stays, because it is a provider
/// extension a compatible upstream may honour — and a strict one that rejects
/// the surviving object is caught by the attempt loop's field-downgrade
/// retry, which strips `reasoning` and re-asks once.
///
/// A body that is not a JSON object, or carries no `reasoning` object, is
/// returned unchanged: there is nothing to fold, and a body this cannot parse
/// is the caller's to fix, not this function's to invent.
fn fold_reasoning_envelope(body: &[u8]) -> Cow<'_, [u8]> {
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Cow::Borrowed(body);
    };
    let Some(object) = value.as_object_mut() else {
        return Cow::Borrowed(body);
    };
    let mut reasoning = match object.remove("reasoning") {
        Some(serde_json::Value::Object(reasoning)) => reasoning,
        // Not an object (or absent): put back whatever was there and leave
        // the body alone — a scalar `reasoning` is the client's own field.
        other => {
            if let Some(other) = other {
                object.insert("reasoning".to_owned(), other);
            }
            return Cow::Borrowed(body);
        }
    };
    if !object.contains_key("reasoning_effort")
        && let Some(effort) = reasoning.get("effort").filter(|v| v.is_string()).cloned()
    {
        object.insert("reasoning_effort".to_owned(), effort);
    }
    reasoning.remove("effort");
    reasoning.remove("summary");
    if !reasoning.is_empty() {
        object.insert("reasoning".to_owned(), serde_json::Value::Object(reasoning));
    }
    Cow::Owned(serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec()))
}

/// Which per-message reasoning fields an OpenAI-compatible upstream accepts.
///
/// The canonical definition lives in `ar-registry`'s quirks table
/// ([`ar_registry::quirks::ReasoningMessagePolicy`]) so the declarative
/// `providerQuirks.json` policy and the type the stripper consumes cannot
/// drift; this re-export keeps the `ar_exec::ReasoningMessagePolicy` path
/// stable for callers.
///
/// EXEC-03's declarative lookup is live: [`Executor::render_request`] asks
/// [`ar_registry::quirks::QuirkCatalog::reasoning_message_policy_for_base_url`]
/// first and falls back to [`reasoning_message_policy_for_base_url`] only when
/// no quirk entry claims the target.
pub use ar_registry::quirks::ReasoningMessagePolicy;

/// The policy a target's `base_url` implies when `providerQuirks.json` has no
/// entry claiming it — the fallback half of the lookup `render_request`
/// performs, kept so an unconfigured or custom provider still gets a sane
/// default.
///
/// The map, by substring of the lowercased URL:
///
/// | Match | Policy | Why |
/// |---|---|---|
/// | `openrouter` | [`ReasoningMessagePolicy::PreserveReasoningDetails`] | OpenRouter documents `reasoning_details` for ordered replay and passes `reasoning_content` through to reasoning upstreams. |
/// | `deepseek`, `z.ai`, `bigmodel`, `moonshot`, `kimi`, `minimax`, `nvidia` | [`ReasoningMessagePolicy::PreserveReasoningContent`] | DeepSeek-style reasoning models require `reasoning_content` back on multi-turn tool calls; NVIDIA NIM's DeepSeek-R1 family emits the same field. **Provisional** — unverified per-model, flip via quirks if a target 4xxs. |
/// | everything else (mistral, groq, openai, kilocode, cline, gemini-compat, unknown custom) | [`ReasoningMessagePolicy::StripAll`] | Strict OpenAI-compatible validators reject the fields; an unknown target is safer stripped than storming. |
///
/// `thought_signature` and `thinking` are stripped under *every* policy:
/// neither is an OpenAI chat-completions spelling, so no target on this wire
/// can want them.
#[must_use]
pub fn reasoning_message_policy_for_base_url(base_url: &str) -> ReasoningMessagePolicy {
    let url = base_url.to_ascii_lowercase();
    if url.contains("openrouter") {
        ReasoningMessagePolicy::PreserveReasoningDetails
    } else if url.contains("deepseek")
        || url.contains("z.ai")
        || url.contains("bigmodel")
        || url.contains("moonshot")
        || url.contains("kimi")
        || url.contains("minimax")
        || url.contains("nvidia")
    {
        ReasoningMessagePolicy::PreserveReasoningContent
    } else {
        ReasoningMessagePolicy::StripAll
    }
}

/// Removes the policy's reasoning fields from every object in `messages[]`,
/// leaving `content`, `tool_calls`, `tool_call_id` and every other member —
/// and every non-`messages` top-level field — untouched.
///
/// Two fast paths keep this off the hot path's critical seconds:
///
/// * the body must contain a `"messages"` member *and* a quoted spelling of
///   at least one field the policy strips — a `/v1/decisions` body
///   (`{state, questions}`) or an ordinary chat request returns
///   [`Cow::Borrowed`] without a JSON parse;
/// * a body that parses but whose messages carry none of the fields returns
///   [`Cow::Borrowed`] too, so the common passthrough stays byte-identical.
///
/// A body that is not a JSON object, or whose `messages` is not an array, is
/// returned unchanged: there is nothing to strip, and a body this cannot
/// parse is the caller's to fix — the same contract
/// [`fold_reasoning_envelope`] keeps.
#[must_use]
pub fn strip_message_reasoning(
    body: &[u8],
    policy: ReasoningMessagePolicy,
) -> Cow<'_, [u8]> {
    let Ok(text) = std::str::from_utf8(body) else {
        return Cow::Borrowed(body);
    };
    if !text.contains("\"messages\"") {
        return Cow::Borrowed(body);
    }
    if !policy
        .stripped_needles()
        .iter()
        .any(|needle| text.contains(needle))
    {
        return Cow::Borrowed(body);
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Cow::Borrowed(body);
    };
    let Some(messages) = value
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Cow::Borrowed(body);
    };
    let mut changed = false;
    for message in messages.iter_mut() {
        let Some(object) = message.as_object_mut() else {
            continue;
        };
        for field in policy.stripped_fields() {
            changed |= object.remove(*field).is_some();
        }
    }
    if !changed {
        return Cow::Borrowed(body);
    }
    Cow::Owned(serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec()))
}

/// Applies only an explicitly configured, allowlisted optional-parameter
/// omission before the ordinary provider model rewrite.
fn adapt_openai_chat(
    canonical: &[u8],
    upstream_model: &str,
    capabilities: &OpenAiChatCapabilities,
) -> Result<Bytes, ExecError> {
    let mut value: serde_json::Value = serde_json::from_slice(canonical)?;
    let Some(object) = value.as_object_mut() else {
        return Err(ExecError::NotAnObject);
    };
    if capabilities.shape == OpenAiChatShape::ChatCompletions
        && !object
            .get("messages")
            .is_some_and(serde_json::Value::is_array)
    {
        return Err(ExecError::UnsupportedContent(
            WireFormat::Openai,
            "a messages array for chat-completions",
        ));
    }
    if !upstream_model.is_empty() {
        object.insert(
            "model".to_owned(),
            serde_json::Value::String(upstream_model.to_owned()),
        );
    }
    for parameter in &capabilities.omit_optional_parameters {
        object.remove(parameter.as_wire());
        // `reasoning` is the Responses envelope's spelling of the same
        // control: a target that rejects one spelling rejects the other, so
        // the omission drops both (any extension members the fold left
        // behind go with it).
        if *parameter == OpenAiOptionalParameter::Reasoning {
            object.remove("reasoning");
        }
    }
    Ok(Bytes::from(serde_json::to_vec(&value)?))
}

/// Whether a capability row declares that an optional parameter is omitted for
/// this target.
///
/// `None` is the no-row case and omits nothing: an unmatched target keeps the
/// historical byte-preserving path, so a parameter the operator never named
/// is never dropped and never suppresses a router-owned field.
fn omits_parameter(
    capabilities: Option<&OpenAiChatCapabilities>,
    parameter: OpenAiOptionalParameter,
) -> bool {
    capabilities
        .is_some_and(|capabilities| capabilities.omit_optional_parameters.contains(&parameter))
}

/// Asks a streaming OpenAI request for the usage counts it will not send
/// otherwise.
///
/// The OpenAI-compatible upstreams put the prompt and completion counts in a
/// terminal stream frame only when the request carries
/// `stream_options.include_usage`; without it the stream ends with no `usage`
/// object at all and the ledger has nothing to record for the request. The
/// field is therefore set by the router rather than left to the caller's
/// client to remember.
///
/// A `stream_options` object the client already sent is merged into, so the
/// members it names survive alongside the router's own. A client value that is
/// not an object names no member and cannot carry the request on the wire, so
/// it is replaced by the object the OpenAI chat wire understands.
///
/// # Errors
///
/// [`ExecError::Encode`] when the body is not valid JSON, or
/// [`ExecError::NotAnObject`] when it is valid JSON but not an object — there
/// is no top-level member to hang `stream_options` on in either case.
fn include_usage(body: Bytes) -> Result<Bytes, ExecError> {
    let mut value: serde_json::Value = serde_json::from_slice(&body)?;
    let Some(object) = value.as_object_mut() else {
        return Err(ExecError::NotAnObject);
    };
    let mut options = match object.remove("stream_options") {
        Some(serde_json::Value::Object(existing)) => existing,
        _ => serde_json::Map::new(),
    };
    options.insert("include_usage".to_owned(), serde_json::Value::Bool(true));
    object.insert(
        "stream_options".to_owned(),
        serde_json::Value::Object(options),
    );
    Ok(Bytes::from(serde_json::to_vec(&value)?))
}

/// Replaces the top-level `"model"` with the provider's spelling.
///
/// Returns the original bytes unchanged when there is no `upstream_model`: the
/// request is already provider-shaped, and inventing a model would hide a
/// misconfigured mapping. `&[u8]` in, `Bytes` out, because both consumers write
/// it straight into a request body.
///
/// # Errors
///
/// [`ExecError::Encode`] when the body is not valid JSON, or
/// [`ExecError::NotAnObject`] when it is valid JSON but not an object — there is
/// no top-level `"model"` to rewrite in either case, and inventing a key would
/// post a body no client wrote.
pub fn rewrite_model(body: &[u8], upstream_model: &str) -> Result<Bytes, ExecError> {
    if upstream_model.is_empty() {
        return Ok(Bytes::copy_from_slice(body));
    }
    let mut value: serde_json::Value = serde_json::from_slice(body)?;
    let Some(obj) = value.as_object_mut() else {
        return Err(ExecError::NotAnObject);
    };
    obj.insert(
        "model".to_owned(),
        serde_json::Value::String(upstream_model.to_owned()),
    );
    serde_json::to_vec(&value)
        .map(Bytes::from)
        .map_err(ExecError::Encode)
}

/// Waits for response headers, racing the caller's abort against the start
/// budget.
///
/// Inline `select!` rather than OmniRoute's merged `AbortSignal`: nothing
/// outlives this await, so there is no listener to remove and no watcher task
/// to keep alive. The timeout covers response *start* only and is dropped as
/// soon as headers land, because a long stream legitimately takes minutes.
async fn await_start(
    send: reqwest::RequestBuilder,
    abort: &CancellationToken,
    budget: Duration,
) -> Result<reqwest::Response, ExecError> {
    tokio::select! {
        // `biased` so an already-aborted caller never pays for a dispatch.
        biased;
        () = abort.cancelled() => Err(ExecError::Aborted),
        () = tokio::time::sleep(budget) => Err(ExecError::StartTimeout(budget)),
        sent = send.send() => sent.map_err(|e| ExecError::Transport(e.to_string())),
    }
}

/// Reads at most `cap` bytes of a response body, and stops reading there.
///
/// The cap is a **read** bound, not a slice bound: `response.bytes()` pulls
/// the whole body into memory and only then does the caller truncate it, so
/// a provider's 20 MB error page was fully resident on every failed attempt.
/// This reads in chunks and abandons the stream as soon as the cap is
/// reached, so the memory a hostile or broken upstream can cost is bounded
/// by `cap` rather than by its imagination.
///
/// A body shorter than the cap is returned whole. A body that errors
/// mid-read yields what was read so far: the error path wants a fragment to
/// classify, not a transport failure to replace it.
async fn read_capped(response: reqwest::Response, cap: usize) -> Bytes {
    use futures::StreamExt as _;
    let mut stream = response.bytes_stream();
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        let room = cap.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        let take = room.min(chunk.len());
        out.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    Bytes::from(out)
}

/// Turns a non-2xx reply into [`ExecError::Upstream`], reading only as much of
/// the body as the error path needs.
///
/// `retry_after` is passed rather than read off the headers so both callers
/// share the single [`parse_retry_after`] — one 24 h cap, one spelling of the
/// RFC, no second place to drift.
async fn upstream_error(response: reqwest::Response, retry_after: Option<Duration>) -> ExecError {
    let status = response.status().as_u16();
    // Read at most `ERROR_BODY_CAP` bytes, and **stop reading** there.
    //
    // `response.bytes()` reads the whole body and the cap only bounded what
    // was *kept*, so a provider whose error page is 20 MB had all 20 MB
    // resident on every failed attempt — the exact heap blowup the cap was
    // written to prevent. The stream is read in chunks and abandoned as soon
    // as the cap is reached.
    let raw = read_capped(response, ERROR_BODY_CAP).await;
    let body = String::from_utf8_lossy(&raw);

    // OpenAI-shaped errors nest the message under `error`; falling back to the
    // truncated raw body means a non-JSON upstream still yields something.
    let message = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.get("message"))
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| body.to_string());

    ExecError::Upstream {
        status,
        message: message.chars().take(ERROR_MESSAGE_CHARS).collect(),
        retry_after,
    }
}

/// A successful upstream response, not yet consumed.
///
/// Holds the live connection: dropping it before the body is drained closes the
/// socket or returns it to the pool.
#[derive(Debug)]
pub struct ChatStream {
    response: reqwest::Response,
    retry_after: Option<Duration>,
    abort: CancellationToken,
    /// The mid-body idle ceiling, taken from the [`ArExec`] that made this
    /// stream so `into_bytes`/`into_sse` cut at the operator's bound, not a
    /// crate constant the operator cannot reach.
    idle_body_timeout: Duration,
    /// The total-life ceiling for this body, when one is configured. Bounds
    /// elapsed time rather than silence, which is the only bound a
    /// non-terminating generation cannot evade — see
    /// [`STREAM_MAX_DURATION_VAR`].
    stream_max_duration: Option<Duration>,
}

impl ChatStream {
    /// The upstream status, always 2xx here.
    pub fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }

    /// `Retry-After` the upstream sent on a 2xx, if any.
    ///
    /// An overloaded stream uses this to ask the *client* to slow down, so it is
    /// surfaced on success too.
    pub fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }

    /// Gives up the wrapper and hands back the live connection.
    fn into_response(self) -> reqwest::Response {
        self.response
    }

    /// Consumes a non-2xx into the triple a router classifies on:
    /// `(status, body, retry_after)`.
    ///
    /// The body is bounded by [`FAILURE_BODY_CAP`] because it is
    /// attacker-adjacent: a provider's error page can be megabytes of HTML, and
    /// the router scans only the first 2 KiB for its stop rows. `retry_after` is
    /// the already-parsed value, so it went through the single
    /// [`parse_retry_after`] — one 24 h cap, one spelling of the RFC, no second
    /// place to drift.
    pub async fn into_failure(self) -> (StatusCode, Bytes, Option<Duration>) {
        let retry_after = self.retry_after;
        let status = self.status();
        // Bounded at the *read*, not only at the slice: `bytes()` would pull
        // the whole error page into memory before the cap was applied.
        let raw = read_capped(self.into_response(), FAILURE_BODY_CAP).await;
        (status, raw, retry_after)
    }

    /// Relays the body as raw chunks, ending the stream on abort or EOF.
    ///
    /// The counterpart to [`ChatStream::into_sse`], and the one `ar-server` uses:
    /// it relays upstream framing *untouched*, so a provider's own `data:`
    /// boundaries and any non-SSE body survive byte-for-byte. Decoding to
    /// `SseEvent` and re-encoding would be a lossy round trip for a proxy whose
    /// job is to not have one.
    ///
    /// `Err` distinguishes an abort from a clean end, which is `None`.
    ///
    /// ponytail: an error *inside* the stream terminates the relay rather than
    /// being dropped. A truncated body is the client's cue that the answer is
    /// incomplete, and silently ending early looks identical to a short answer.
    pub fn into_bytes(self) -> impl Stream<Item = Result<Bytes, ExecError>> + Send + use<> {
        let Self {
            response,
            abort,
            idle_body_timeout,
            stream_max_duration,
            ..
        } = self;
        stream! {
            let mut body = response.bytes_stream();
            let max_deadline = stream_max_duration.map(|d| std::time::Instant::now() + d);
            loop {
                // The per-poll wait is the *tighter* of the two ceilings: the
                // idle bound catches a silent socket, the total bound catches
                // a generation that never ends but never pauses either.
                let (wait, total_hit) = match max_deadline {
                    Some(d) => {
                        let left = d.saturating_duration_since(std::time::Instant::now());
                        if left.is_zero() {
                            yield Err(ExecError::Transport(format!(
                                "upstream body exceeded {}s total",
                                stream_max_duration.map_or(0, |m| m.as_secs())
                            )));
                            break;
                        }
                        (idle_body_timeout.min(left), left <= idle_body_timeout)
                    }
                    None => (idle_body_timeout, false),
                };
                // `biased` so an already-aborted caller is observed before
                // another blocking read is attempted.
                let read = tokio::select! {
                    biased;
                    () = abort.cancelled() => Err(ExecError::Aborted),
                    next = tokio::time::timeout(
                        wait,
                        tokio_stream::StreamExt::next(&mut body),
                    ) => match next {
                        Ok(item) => Ok(item),
                        Err(_) if total_hit => Err(ExecError::Transport(format!(
                            "upstream body exceeded {}s total",
                            stream_max_duration.map_or(0, |m| m.as_secs())
                        ))),
                        Err(_) => Err(ExecError::Transport(format!(
                            "upstream body idle for {}s",
                            idle_body_timeout.as_secs()
                        ))),
                    },
                };
                match read {
                    Err(e) => {
                        yield Err(e);
                        break;
                    }
                    Ok(Some(Err(e))) => {
                        yield Err(ExecError::Transport(e.to_string()));
                        break;
                    }
                    Ok(Some(Ok(bytes))) => yield Ok(bytes),
                    Ok(None) => break,
                }
            }
        }
    }

    /// Relays a Bedrock event stream as OpenAI chat SSE, ending with `[DONE]`.
    ///
    /// The Bedrock counterpart of [`Self::into_bytes`]: its frames are binary, so
    /// the raw relay cannot serve them. `model` is the name the client asked for,
    /// echoed in every chunk.
    pub fn into_bedrock_sse(
        self,
        model: &str,
    ) -> impl Stream<Item = Result<Bytes, ExecError>> + Send + use<> {
        bedrock::relay(self.into_bytes(), model.to_owned())
    }

    /// Synthesizes an OpenAI chat SSE stream from a whole GitLab `code_suggestions`
    /// reply. The reply is read in full first; see the `gitlab` module.
    pub fn into_gitlab_sse(
        self,
        model: &str,
    ) -> impl Stream<Item = Result<Bytes, ExecError>> + Send + use<> {
        gitlab::relay(self.into_bytes(), model.to_owned())
    }

    /// Decodes the body as an SSE stream of payloads.
    ///
    /// Returns `impl Stream`, not a boxed one: the generator type is unnamed but
    /// statically dispatched, so no `dyn` sits on this path.
    ///
    /// Backpressure is inherent rather than configured. The stream pulls one
    /// chunk per poll and yields only what it has decoded, so there is no
    /// channel to bound and no way to accumulate ahead of a slow consumer.
    ///
    /// Ends on `data: [DONE]` or on upstream EOF, whichever comes first.
    pub fn into_sse(self) -> impl Stream<Item = Result<SseEvent, ExecError>> + Send + use<> {
        let Self {
            response,
            abort,
            idle_body_timeout,
            stream_max_duration,
            ..
        } = self;
        stream! {
            let mut decoder = SseDecoder::new(DEFAULT_FRAME_CAP);
            let mut body = response.bytes_stream();
            let max_deadline = stream_max_duration.map(|d| std::time::Instant::now() + d);

            loop {
                // Same two-ceiling rule as `into_bytes`: idle catches a silent
                // socket, total catches a generation that never ends.
                let (wait, total_hit) = match max_deadline {
                    Some(d) => {
                        let left = d.saturating_duration_since(std::time::Instant::now());
                        if left.is_zero() {
                            yield Err(ExecError::Transport(format!(
                                "upstream body exceeded {}s total",
                                stream_max_duration.map_or(0, |m| m.as_secs())
                            )));
                            break;
                        }
                        (idle_body_timeout.min(left), left <= idle_body_timeout)
                    }
                    None => (idle_body_timeout, false),
                };
                // `biased` so an already-aborted caller is observed before
                // another blocking read is attempted. `Err` distinguishes an
                // abort from upstream EOF, which is also `None`.
                let read = tokio::select! {
                    biased;
                    () = abort.cancelled() => Err(ExecError::Aborted),
                    next = tokio::time::timeout(
                        wait,
                        tokio_stream::StreamExt::next(&mut body),
                    ) => match next {
                        Ok(item) => Ok(item),
                        Err(_) if total_hit => Err(ExecError::Transport(format!(
                            "upstream body exceeded {}s total",
                            stream_max_duration.map_or(0, |m| m.as_secs())
                        ))),
                        Err(_) => Err(ExecError::Transport(format!(
                            "upstream body idle for {}s",
                            idle_body_timeout.as_secs()
                        ))),
                    },
                };

                let chunk = match read {
                    Err(e) => {
                        yield Err(e);
                        break;
                    }
                    Ok(chunk) => chunk,
                };

                match chunk {
                    // Upstream closed: flush any unterminated frame so a
                    // provider that omits the final blank line still yields its
                    // last payload.
                    None => {
                        if let Some(event) = decoder.finish() {
                            yield Ok(event);
                        }
                        break;
                    }
                    Some(Err(e)) => {
                        yield Err(ExecError::Transport(e.to_string()));
                        break;
                    }
                    Some(Ok(bytes)) => {
                        if let Err(e) = decoder.feed(&bytes) {
                            yield Err(e.into());
                            break;
                        }
                    }
                }

                while let Some(event) = decoder.next_event() {
                    yield Ok(event);
                }
            }
        }
    }
}

/// Merges the outbound headers in OmniRoute's precedence order.
///
/// `base.ts:500` sets `Content-Type` first so provider config can override it,
/// then auth, then `Accept` last so provider config *cannot* override it.
///
/// # TODO(#p0-align)
/// `ProviderDef` still needs `auth_header` / `auth_prefix` (both present in
/// OmniRoute's `RegistryEntry`) before non-`Bearer` providers work without a
/// hand-written header: `gemini`'s `x-goog-api-key`, `azure-ai`'s `api-key`,
/// `clarifai`'s `Key`. A file-declared provider covers those today by spelling
/// the header out; the catalog still cannot.
fn build_headers(
    wire: crate::WireFormat,
    api_key: &str,
    stream: bool,
    extra: &BTreeMap<String, String>,
) -> reqwest::header::HeaderMap {
    // Bedrock's stream is AWS's binary event stream, not SSE, and it is named as
    // such in `Accept`; every other streamed wire asks for SSE.
    let accept = match (wire, stream) {
        (crate::WireFormat::Bedrock, true) => "application/vnd.amazon.eventstream",
        (_, true) => "text/event-stream",
        (_, false) => "application/json",
    };
    // The GitLab monolith answers whole JSON even when the client streams.
    let accept = if wire == crate::WireFormat::Gitlab {
        "application/json"
    } else {
        accept
    };
    let mut headers =
        headers_for_class(auth_class(wire), api_key, "application/json", accept, extra);
    // The Messages API rejects a request without its version header. `x-api-key`
    // is deliberately not added: the Claude OAuth path shares this wire and sends
    // its bearer token, which a key header would misread.
    if wire == crate::WireFormat::Anthropic {
        headers.insert(
            reqwest::header::HeaderName::from_static("anthropic-version"),
            reqwest::header::HeaderValue::from_static("2023-06-01"),
        );
    }
    headers
}

/// The credential header this wire accepts.
///
/// The Gemini API takes its key in `x-goog-api-key` and rejects a bearer: the
/// same member URL answers `200` with that header and `401` with
/// `Authorization: Bearer`, so a provider that is present, keyed and reachable
/// reports as an auth failure when the wrong header name is used. Antigravity is
/// deliberately *not* in this arm — it is a different host with its own
/// credential, and treating it as Gemini would be the invented wire format
/// AGENTS.md forbids.
#[must_use]
const fn auth_class(wire: crate::WireFormat) -> AuthClass {
    match wire {
        crate::WireFormat::Gemini => AuthClass::GoogApiKey,
        crate::WireFormat::Openai
        | crate::WireFormat::Anthropic
        | crate::WireFormat::OpenaiResponses
        | crate::WireFormat::Antigravity
        | crate::WireFormat::Cursor
        | crate::WireFormat::Clova
        | crate::WireFormat::Custom
        | crate::WireFormat::Kiro
        | crate::WireFormat::Bedrock
        | crate::WireFormat::Gitlab => AuthClass::ApiKey,
    }
}

/// The shared header merge, parameterised by content type and accept.
///
/// [`build_headers`] is the chat spelling of this; the media family needs the
/// same layers with a different `Content-Type` (multipart for the audio
/// endpoints), and a second implementation would be a second place for the auth
/// precedence to drift.
pub(crate) fn headers_for(
    api_key: &str,
    content_type: &str,
    accept: &str,
    extra: &BTreeMap<String, String>,
) -> reqwest::header::HeaderMap {
    headers_for_class(AuthClass::ApiKey, api_key, content_type, accept, extra)
}

/// [`headers_for`] with the credential class named rather than fixed.
///
/// The merge is one function so the layer order cannot drift between the chat
/// path and the media family; only the auth class differs.
fn headers_for_class(
    auth: AuthClass,
    api_key: &str,
    content_type: &str,
    accept: &str,
    extra: &BTreeMap<String, String>,
) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::with_capacity(3);
    // A content type the caller computed cannot be a static value; an
    // unencodable one is dropped for the same reason an unencodable credential
    // is — the upstream's own 4xx is the honest signal.
    if let Ok(value) = reqwest::header::HeaderValue::from_str(content_type) {
        headers.insert(reqwest::header::CONTENT_TYPE, value);
    }

    // A provider-declared header with a name or value reqwest rejects is
    // dropped for the same reason: the upstream's 4xx names the bad header, and
    // failing the whole request here would hide which of the two it was.
    headers.extend(extra.iter().filter_map(|(name, value)| {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes()).ok()?;
        let value = reqwest::header::HeaderValue::from_str(value).ok()?;
        Some((name, value))
    }));

    // Exhaustive, not `_`: adding an `AuthClass` variant must fail to compile
    // here rather than silently ship an unauthenticated request.
    match auth {
        AuthClass::ApiKey => attach_bearer(&mut headers, api_key),
        AuthClass::GoogApiKey => attach_header(&mut headers, "x-goog-api-key", api_key),
    }

    // Set after auth so it wins, matching `default.ts:672`.
    if let Ok(value) = reqwest::header::HeaderValue::from_str(accept) {
        headers.insert(reqwest::header::ACCEPT, value);
    }
    headers
}

/// Sets `Authorization: Bearer <secret>`, skipping an unencodable secret.
///
/// A key containing a header-illegal byte cannot be a valid credential, and
/// reqwest has no per-header error to report — so the credential is dropped and
/// the upstream's 401 is the signal, rather than failing the whole request here
/// for a value that was never going to authenticate.
fn attach_bearer(headers: &mut reqwest::header::HeaderMap, secret: &str) {
    if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {secret}")) {
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
}

/// Sets `name: <secret>`, skipping an unencodable secret.
///
/// The same trade as [`attach_bearer`], for a provider that names its own header:
/// a secret reqwest cannot encode is not going to authenticate, so it is dropped
/// and the upstream's 401 is the signal.
fn attach_header(headers: &mut reqwest::header::HeaderMap, name: &'static str, secret: &str) {
    // `name` is a compile-time constant at every call site, so `from_static`'s
    // panic-on-invalid cannot be reached; only the secret needs a runtime check.
    if let Ok(value) = reqwest::header::HeaderValue::from_str(secret) {
        headers.insert(reqwest::header::HeaderName::from_static(name), value);
    }
}

/// Response-start budget: the provider cap for a stream, the base budget
/// otherwise. Mirrors `resolveFetchStartTimeout` in
/// `utils/fetchStartTimeoutPolicy.ts`.
///
/// `provider_cap` is the provider's own measured ceiling, if it has one. It can
/// only ever **raise** the build-wide cap: the default is the floor every
/// provider was measured to need, so a configured number below it is a mistake,
/// not a tighter budget. A non-streamed dispatch is never affected — a whole
/// reply legitimately takes as long as it takes.
///
/// `remaining` is what is left of the request's total budget. It is the
/// **lower** bound of the two: an attempt that could wait past the request's
/// own deadline would spend the whole budget on one target and leave the
/// chain no time to fail over to a healthy sibling. This is the two-stall
/// case `docs/22` D10 records, and the bound is what makes it recoverable.
fn start_timeout(
    stream: bool,
    provider_cap: Option<Duration>,
    remaining: Option<Duration>,
) -> Duration {
    let budget = if stream {
        let cap = provider_cap.map_or(STREAM_START_TIMEOUT_CAP, |c| {
            c.max(STREAM_START_TIMEOUT_CAP)
        });
        BASE_START_TIMEOUT.min(cap)
    } else {
        BASE_START_TIMEOUT
    };
    match remaining {
        // A budget already spent is no budget: the attempt is abandoned at
        // once, which is what lets the loop move to the next target rather
        // than wait out a deadline that has already passed.
        Some(left) => budget.min(left),
        None => budget,
    }
}

/// Reads `Retry-After` off a response, ignoring an absent or non-UTF-8 value.
fn retry_after_of(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get("retry-after")?.to_str().ok()?;
    parse_retry_after(Some(raw), SystemTime::now())
}

/// Parses a `Retry-After` header into a delay.
///
/// Accepts both RFC forms — delta-seconds and HTTP-date — and returns `None`
/// when the header is absent, unparseable or already past. Never invents a
/// default: a missing header means "no instruction", and a guessed delay would
/// turn upstream silence into an invented backoff. Delta-seconds are parsed
/// strictly, so a fraction or unit suffix is rejected rather than truncated,
/// and the 24h ceiling matches OmniRoute's `MAX_RETRY_MS`.
///
/// `now` is injected so the HTTP-date branch is testable without a clock.
pub fn parse_retry_after(raw: Option<&str>, now: SystemTime) -> Option<Duration> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }

    let delay = match raw.parse::<u64>() {
        Ok(secs) if secs > 0 => Duration::from_secs(secs),
        // `Retry-After: 0` means "retry now", which the caller already is doing.
        Ok(_) => return None,
        Err(_) => {
            let at = httpdate::parse_http_date(raw).ok()?;
            at.duration_since(now).ok()?.max(Duration::ZERO)
        }
    };

    (delay > Duration::ZERO).then(|| delay.min(MAX_RETRY_AFTER))
}

// `ArExec` is shared across tasks and `ChatStream` moves between them; prove
// both at compile time rather than discovering it from a spawn error at runtime.
const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ArExec>();
    assert_send::<ChatStream>();
};

#[cfg(test)]
mod tests {
    use super::*;

    /// Field-by-field rather than a `Default` spread: `ar-registry` extends
    /// `ProviderDef` in parallel, and a `Default` would silently inherit a
    /// default price or executor where "none" is what a test means.
    fn provider(stream_key: &str) -> ProviderDef {
        ProviderDef {
            base_url: "https://api.test/v1".into(),
            endpoint: None,
            wire_format: WireFormat::Openai,
            auth: AuthClass::ApiKey,
            env_hint: stream_key.into(),
            models: vec![],
            prices: Default::default(),
            executor: "default".into(),
            auth_kind: "api_key".into(),
            flat_rate: false,
            headers: Default::default(),
        }
    }

    fn extra(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn sets_accept_sse_when_streaming() {
        let headers = build_headers(WireFormat::Openai, "sk-x", true, &BTreeMap::new());
        assert_eq!(headers[reqwest::header::ACCEPT], "text/event-stream");
    }

    /// The env override is read through the process environment, which is
    /// global: the test serialises with a lock so two of these cannot race,
    /// and restores the variable so a later test sees the default path.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Sets [`IDLE_BODY_TIMEOUT_VAR`] for one call, clearing it after.
    ///
    /// Mirrors `ar_server::config`'s `with_env`: the guard serialises the
    /// module's only writers to the environment.
    fn with_idle_env<T>(value: &str, read: impl FnOnce() -> T) -> T {
        let _held = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the guard above holds this module's only claim on the
        // environment, and the variable is cleared before it is released.
        unsafe { std::env::set_var(IDLE_BODY_TIMEOUT_VAR, value) };
        let out = read();
        // SAFETY: as above — still holding the guard.
        unsafe { std::env::remove_var(IDLE_BODY_TIMEOUT_VAR) };
        out
    }

    #[test]
    fn reads_idle_body_timeout_from_env_when_set() {
        let secs = with_idle_env("600", idle_body_timeout_from_env);
        assert_eq!(secs, Duration::from_secs(600));
    }

    #[test]
    fn keeps_idle_body_timeout_default_when_env_is_garbage() {
        let secs = with_idle_env("not-a-number", idle_body_timeout_from_env);
        assert_eq!(secs, IDLE_BODY_TIMEOUT);
    }

    #[test]
    fn keeps_idle_body_timeout_default_when_env_is_empty_or_unset() {
        assert_eq!(
            with_idle_env("", idle_body_timeout_from_env),
            IDLE_BODY_TIMEOUT
        );
        assert_eq!(idle_body_timeout_from_env(), IDLE_BODY_TIMEOUT);
    }

    /// Same serialisation rule as [`with_idle_env`], for the total cap's own
    /// variable — the two tests must not race on the shared [`ENV_LOCK`].
    fn with_max_env<T>(value: &str, read: impl FnOnce() -> T) -> T {
        let _held = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the guard above holds this module's only claim on the
        // environment, and the variable is cleared before it is released.
        unsafe { std::env::set_var(STREAM_MAX_DURATION_VAR, value) };
        let out = read();
        // SAFETY: as above — still holding the guard.
        unsafe { std::env::remove_var(STREAM_MAX_DURATION_VAR) };
        out
    }

    #[test]
    fn reads_stream_max_duration_from_env_when_set() {
        let cap = with_max_env("900", stream_max_duration_from_env);
        assert_eq!(cap, Some(Duration::from_secs(900)));
    }

    #[test]
    fn stream_max_duration_is_none_when_env_is_garbage_zero_or_unset() {
        assert_eq!(with_max_env("0", stream_max_duration_from_env), None);
        assert_eq!(
            with_max_env("not-a-number", stream_max_duration_from_env),
            None
        );
        assert_eq!(with_max_env("", stream_max_duration_from_env), None);
        assert_eq!(stream_max_duration_from_env(), None);
    }

    #[test]
    fn sets_accept_json_when_not_streaming() {
        let headers = build_headers(WireFormat::Openai, "sk-x", false, &BTreeMap::new());
        assert_eq!(headers[reqwest::header::ACCEPT], "application/json");
    }

    #[test]
    fn sets_bearer_when_api_key_present() {
        let headers = build_headers(WireFormat::Openai, "sk-abc", false, &BTreeMap::new());
        assert_eq!(headers[reqwest::header::AUTHORIZATION], "Bearer sk-abc");
    }

    #[test]
    fn skips_bearer_when_secret_has_illegal_header_byte() {
        let headers = build_headers(WireFormat::Openai, "sk\ninjected", false, &BTreeMap::new());
        assert!(!headers.contains_key(reqwest::header::AUTHORIZATION));
    }

    #[test]
    fn sends_the_messages_version_header_on_the_anthropic_wire_only() {
        let anthropic = build_headers(WireFormat::Anthropic, "k", false, &extra(&[]));
        let openai = build_headers(WireFormat::Openai, "k", false, &extra(&[]));

        assert_eq!(anthropic["anthropic-version"], "2023-06-01");
        assert!(openai.get("anthropic-version").is_none());
    }

    #[test]
    fn sends_a_provider_declared_header_when_one_is_configured() {
        let headers = build_headers(
            WireFormat::Openai,
            "sk-x",
            false,
            &extra(&[("x-api-key", "abc")]),
        );
        assert_eq!(headers["x-api-key"], "abc");
    }

    #[test]
    fn keeps_accept_when_a_provider_declares_its_own() {
        // The precedence contract: a provider config overrides the content type
        // but cannot claim to be something other than SSE.
        let headers = build_headers(
            WireFormat::Openai,
            "sk-x",
            true,
            &extra(&[("accept", "application/json")]),
        );
        assert_eq!(headers[reqwest::header::ACCEPT], "text/event-stream");
    }

    #[test]
    fn skips_a_provider_header_when_its_name_is_invalid() {
        let headers = build_headers(
            WireFormat::Openai,
            "sk-x",
            false,
            &extra(&[("bad header", "v")]),
        );
        assert!(
            !format!("{headers:?}").contains("bad header"),
            "{headers:?}"
        );
    }

    #[test]
    fn rewrites_model_to_provider_spelling() {
        let got = rewrite_model(br#"{"model":"auto","stream":true}"#, "llama-3.3-70b")
            .expect("object body");
        let v: serde_json::Value = serde_json::from_slice(&got).expect("still JSON");
        assert_eq!(v["model"], serde_json::json!("llama-3.3-70b"));
    }

    #[test]
    fn preserves_other_fields_when_rewriting_model() {
        let got = rewrite_model(br#"{"model":"a","stream":true}"#, "b").expect("object body");
        let v: serde_json::Value = serde_json::from_slice(&got).expect("still JSON");
        assert_eq!(v["stream"], serde_json::json!(true));
    }

    #[test]
    fn adapts_only_declared_optional_parameters_for_the_exact_target_model() {
        let exec = ArExec::new().expect("client");
        let raw = br#"{"model":"deep-stack","messages":[{"role":"user","content":"hi"}],"temperature":0.2,"tools":[{"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}],"vendor_extension":{"keep":true}}"#;
        let mut rows = BTreeMap::new();
        rows.insert(
            "minimax-model".to_owned(),
            ar_config::OpenAiChatCapabilities {
                omit_optional_parameters: [ar_config::OpenAiOptionalParameter::Temperature]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let mut first = dispatch_shape(WireFormat::Openai, "minimax-model");
        first.openai_chat_capabilities = Some(&rows);
        let adapted = exec
            .render_request(&first, raw)
            .expect("target adapter renders");
        let adapted: serde_json::Value = serde_json::from_slice(&adapted).expect("json");
        assert_eq!(adapted["model"], "minimax-model");
        assert!(adapted.get("temperature").is_none());
        assert_eq!(adapted["tools"][0]["function"]["name"], "lookup");
        assert_eq!(adapted["vendor_extension"]["keep"], true);
        assert_eq!(adapted["messages"][0]["content"], "hi");

        let mut fallback = dispatch_shape(WireFormat::Openai, "deepseek-model");
        fallback.openai_chat_capabilities = Some(&rows);
        let passed = exec
            .render_request(&fallback, raw)
            .expect("unmatched target keeps passthrough");
        let passed: serde_json::Value = serde_json::from_slice(&passed).expect("json");
        assert_eq!(passed["temperature"], 0.2);
        assert_eq!(passed["tools"][0]["function"]["name"], "lookup");
        assert_eq!(passed["vendor_extension"]["keep"], true);
    }

    /// A streaming OpenAI dispatch carries the usage request itself: the
    /// OpenAI-compatible upstreams send the prompt and completion counts only
    /// when the request names them, so a stream without this field ends with no
    /// `usage` object and the ledger records nothing for the request.
    #[test]
    fn asks_a_streaming_openai_request_for_its_usage() {
        let exec = ArExec::new().expect("client");
        let d = dispatch_shape(WireFormat::Openai, "m");

        let bytes = exec.render_request(&d, CANONICAL).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(
            value["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{value}"
        );
    }

    /// A non-streaming reply carries the same usage object without the field,
    /// so asking for it there would be a request the provider never needed.
    #[test]
    fn leaves_a_non_streaming_openai_request_without_stream_options() {
        let exec = ArExec::new().expect("client");
        let mut d = dispatch_shape(WireFormat::Openai, "m");
        d.stream = false;
        let body = br#"{"model":"m","messages":[],"stream":false}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert!(value.get("stream_options").is_none(), "{value}");
    }

    /// The opt-out is the operator's word on a target that rejects the field
    /// outright (`400 Unsupported parameter(s): stream_options`), so the router
    /// sends no such field to that model at all.
    #[test]
    fn skips_the_usage_request_when_the_target_omits_stream_options() {
        let exec = ArExec::new().expect("client");
        let mut rows = BTreeMap::new();
        rows.insert(
            "strict-target".to_owned(),
            ar_config::OpenAiChatCapabilities {
                omit_optional_parameters: [ar_config::OpenAiOptionalParameter::StreamOptions]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let mut d = dispatch_shape(WireFormat::Openai, "strict-target");
        d.openai_chat_capabilities = Some(&rows);

        let bytes = exec.render_request(&d, CANONICAL).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert!(value.get("stream_options").is_none(), "{value}");
    }

    /// The opt-out names one parameter, not the whole row: a target that omits
    /// `reasoning` still gets the usage request, because the two choices are
    /// independent.
    #[test]
    fn asks_for_usage_when_the_target_omits_something_else() {
        let exec = ArExec::new().expect("client");
        let mut rows = BTreeMap::new();
        rows.insert(
            "reasoning-target".to_owned(),
            ar_config::OpenAiChatCapabilities {
                omit_optional_parameters: [ar_config::OpenAiOptionalParameter::Reasoning]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );
        let mut d = dispatch_shape(WireFormat::Openai, "reasoning-target");
        d.openai_chat_capabilities = Some(&rows);

        let bytes = exec.render_request(&d, CANONICAL).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(
            value["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{value}"
        );
    }

    /// A client that sent its own `stream_options` keeps the members it named:
    /// the router merges the usage request into the object rather than
    /// replacing it.
    #[test]
    fn merges_the_usage_request_into_a_client_stream_options_object() {
        let exec = ArExec::new().expect("client");
        let d = dispatch_shape(WireFormat::Openai, "m");
        let body = br#"{"model":"m","messages":[],"stream":true,
            "stream_options":{"other_member":"keep"}}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(
            value["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{value}"
        );
        assert_eq!(value["stream_options"]["other_member"], "keep", "{value}");
    }

    /// The field belongs to the OpenAI chat wire alone: Anthropic and Gemini
    /// carry their usage in their own stream dialect, and a `stream_options`
    /// object on either body is a field the upstream does not know.
    #[test]
    fn leaves_the_other_wires_without_stream_options() {
        let exec = ArExec::new().expect("client");
        for dialect in [WireFormat::Anthropic, WireFormat::Gemini] {
            let bytes = exec
                .render_request(&dispatch_shape(dialect, "m"), CANONICAL)
                .expect("rendered");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

            assert!(
                value.get("stream_options").is_none(),
                "{dialect:?}: {value}"
            );
        }
    }

    /// The no-capability-row path is the historical one, and it still rewrites
    /// the model: the usage request rides on the same bytes rather than
    /// replacing them.
    #[test]
    fn keeps_the_model_rewrite_when_no_capability_row_matches() {
        let exec = ArExec::new().expect("client");
        let d = dispatch_shape(WireFormat::Openai, "llama-3.3-70b");

        let bytes = exec.render_request(&d, CANONICAL).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(value["model"], "llama-3.3-70b", "{value}");
        assert_eq!(
            value["stream_options"]["include_usage"],
            serde_json::json!(true),
            "{value}"
        );
    }

    #[test]
    fn passes_body_through_when_no_model_configured() {
        let raw = br#"{"model":"x"}"#;
        assert_eq!(
            rewrite_model(raw, "").expect("passthrough"),
            Bytes::from_static(raw)
        );
    }

    #[test]
    fn reports_not_an_object_when_body_is_an_array() {
        assert!(matches!(
            rewrite_model(b"[1,2]", "m"),
            Err(ExecError::NotAnObject)
        ));
    }

    /// A chat body carrying every reasoning spelling on one assistant turn,
    /// plus the tool call that must survive the strip untouched.
    const REASONING_BODY: &[u8] = br#"{"model":"m","messages":[
        {"role":"user","content":"hi"},
        {"role":"assistant","content":"",
         "reasoning_content":"deep thoughts",
         "reasoning_details":[{"type":"reasoning.text","text":"deep thoughts"}],
         "thought_signature":"sig-1",
         "thinking":{"type":"thinking","thinking":"hmm"},
         "tool_calls":[{"id":"c1","type":"function",
             "function":{"name":"add","arguments":"{\"a\":1}"}}]},
        {"role":"tool","tool_call_id":"c1","content":"2"}]}"#;

    /// `dispatch_shape` names `api.test`; these tests need real provider hosts,
    /// so the base URL is swapped on the returned bundle.
    fn dispatch_at<'a>(base_url: &'a str) -> Dispatch<'a> {
        let mut d = dispatch_shape(WireFormat::Openai, "m");
        d.base_url = base_url;
        d.stream = false;
        d
    }

    #[test]
    fn strips_reasoning_content_for_a_mistral_target() {
        // The live P1: Mistral's pydantic validator answers 422
        // `extra_forbidden` on `messages[N].reasoning_content` — 83 of them
        // before this fix — so the field must never reach the wire.
        let exec = ArExec::new().expect("client");
        let d = dispatch_at("https://api.mistral.ai/v1");

        let bytes = exec.render_request(&d, REASONING_BODY).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let message = &value["messages"][1];

        for field in [
            "reasoning_content",
            "reasoning_details",
            "thought_signature",
            "thinking",
        ] {
            assert!(message.get(field).is_none(), "{field} survived: {message}");
        }
        // The tool call and its pairing are the request's actual content.
        assert_eq!(message["tool_calls"][0]["id"], "c1", "{message}");
        assert_eq!(message["tool_calls"][0]["function"]["name"], "add");
        assert_eq!(value["messages"][2]["tool_call_id"], "c1");
        assert_eq!(value["messages"][2]["content"], "2");
    }

    #[test]
    fn strips_reasoning_content_for_a_groq_target() {
        // Groq names the same rejection in prose: `'messages.3' : property
        // 'reasoning_content' is unsupported` — the 400 the field-downgrade
        // retry currently spends a round-trip discovering.
        let exec = ArExec::new().expect("client");
        let d = dispatch_at("https://api.groq.com/openai/v1");

        let bytes = exec.render_request(&d, REASONING_BODY).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert!(
            value["messages"][1].get("reasoning_content").is_none(),
            "{value}"
        );
        assert!(value["messages"][1].get("reasoning_details").is_none());
    }

    #[test]
    fn preserves_reasoning_content_for_a_deepseek_target() {
        // DeepSeek-style reasoning models require `reasoning_content` back on
        // multi-turn tool calls; stripping it would degrade the replay the
        // client asked for.
        let exec = ArExec::new().expect("client");
        let d = dispatch_at("https://api.deepseek.com/v1");

        let bytes = exec.render_request(&d, REASONING_BODY).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let message = &value["messages"][1];

        assert_eq!(message["reasoning_content"], "deep thoughts", "{message}");
        // The other spellings are not OpenAI chat fields anywhere.
        assert!(message.get("reasoning_details").is_none(), "{message}");
        assert!(message.get("thought_signature").is_none(), "{message}");
        assert!(message.get("thinking").is_none(), "{message}");
    }

    #[test]
    fn preserves_reasoning_details_for_an_openrouter_target() {
        // OpenRouter replays `reasoning_details` for its `:exacto` ordering,
        // so the details policy keeps both OpenAI spellings and drops only
        // the foreign-wire ones.
        let exec = ArExec::new().expect("client");
        let d = dispatch_at("https://openrouter.ai/api/v1");

        let bytes = exec.render_request(&d, REASONING_BODY).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let message = &value["messages"][1];

        assert_eq!(message["reasoning_content"], "deep thoughts", "{message}");
        assert_eq!(
            message["reasoning_details"][0]["type"],
            "reasoning.text",
            "{message}"
        );
        assert!(message.get("thought_signature").is_none(), "{message}");
        assert!(message.get("thinking").is_none(), "{message}");
    }

    #[test]
    fn strips_every_reasoning_spelling_for_an_unknown_target() {
        // `api.test` matches no preserve rule, so the safe default applies:
        // an operator-declared custom endpoint is treated like every other
        // strict validator until providerQuirks says otherwise.
        let exec = ArExec::new().expect("client");
        let d = dispatch_at("https://api.test/v1");

        let bytes = exec.render_request(&d, REASONING_BODY).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        for field in [
            "reasoning_content",
            "reasoning_details",
            "thought_signature",
            "thinking",
        ] {
            assert!(
                value["messages"][1].get(field).is_none(),
                "{field} survived: {value}"
            );
        }
    }

    #[test]
    fn passes_a_decision_body_through_byte_for_byte() {
        // `/v1/decisions` and `/v1/systemone` share this wire with bodies
        // like `{state, questions}` — no `messages` member at all. The strip
        // must not even parse them: the answer is the input bytes.
        let exec = ArExec::new().expect("client");
        let mut d = dispatch_at("https://api.mistral.ai/v1");
        // No provider-local model: `rewrite_model` stays a passthrough, so
        // the assertion below measures the strip alone.
        d.upstream_model = "";
        // `thinking` inside a *value* proves the scan keys on message fields,
        // not on the word appearing anywhere in the body.
        let body = br#"{"state":{"context":"is it thinking about rain?"},
            "questions":[{"id":"q1","text":"thinking cap?"}]}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");

        assert_eq!(bytes.as_ref(), body, "decision bodies pass through verbatim");
    }

    #[test]
    fn borrows_the_body_when_no_reasoning_field_is_present() {
        // The fast path: an ordinary chat body returns `Cow::Borrowed`, so a
        // request with nothing to strip never pays for a parse-and-reserialize.
        let body = br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;

        let stripped = strip_message_reasoning(body, ReasoningMessagePolicy::StripAll);

        assert!(matches!(stripped, Cow::Borrowed(_)), "{stripped:?}");
        assert_eq!(stripped.as_ref(), body);
    }

    #[test]
    fn borrows_a_decision_shaped_body_even_under_strip_all() {
        let body = br#"{"state":{},"questions":[]}"#;

        let stripped = strip_message_reasoning(body, ReasoningMessagePolicy::StripAll);

        assert!(matches!(stripped, Cow::Borrowed(_)), "{stripped:?}");
    }

    #[test]
    fn maps_provider_hosts_onto_the_reasoning_policy() {
        assert_eq!(
            reasoning_message_policy_for_base_url("https://api.mistral.ai/v1"),
            ReasoningMessagePolicy::StripAll
        );
        assert_eq!(
            reasoning_message_policy_for_base_url("https://api.groq.com/openai/v1"),
            ReasoningMessagePolicy::StripAll
        );
        assert_eq!(
            reasoning_message_policy_for_base_url("https://api.deepseek.com/v1"),
            ReasoningMessagePolicy::PreserveReasoningContent
        );
        assert_eq!(
            reasoning_message_policy_for_base_url("https://api.z.ai/api/paas/v4"),
            ReasoningMessagePolicy::PreserveReasoningContent
        );
        assert_eq!(
            reasoning_message_policy_for_base_url("https://openrouter.ai/api/v1"),
            ReasoningMessagePolicy::PreserveReasoningDetails
        );
        assert_eq!(
            reasoning_message_policy_for_base_url("https://example.com/custom"),
            ReasoningMessagePolicy::StripAll
        );
    }

    /// A canonical body in the shape `ar-route` hands the executor, carrying a
    /// system turn and a user turn so every renderer's hoisting is exercised.
    const CANONICAL: &[u8] =
        br#"{"model":"auto","messages":[{"role":"system","content":"be terse"},{"role":"user","content":"hi"}],"max_tokens":64,"stream":true}"#;

    /// The header map every dispatch below carries. A `static` rather than a
    /// `&BTreeMap::new()` temporary, which would not outlive the returned bundle.
    static NO_HEADERS: BTreeMap<String, String> = BTreeMap::new();

    /// A dispatch bundle naming one wire, as a provider's config would. Generic
    /// over the model borrow rather than pinned to `'static`, since the header map
    /// outlives it but the `&str` need not.
    fn dispatch_shape<'a>(dialect: WireFormat, model: &'a str) -> Dispatch<'a> {
        Dispatch {
            base_url: "https://api.test/v1",
            endpoint: None,
            wire_format: dialect,
            api_key: "sk-x",
            upstream_model: model,
            stream: true,
            headers: &NO_HEADERS,
            openai_chat_capabilities: None,
            stream_start_timeout: None,
            remaining_budget: None,
        }
    }

    /// Renders `CANONICAL` through `d` and returns the body as text, asserting
    /// along the way that it is JSON — a renderer that emitted prose would fail
    /// here rather than pass a substring test below. The parsed value comes back
    /// too, because `serde_json::Map` is a `BTreeMap` here and so the serialised
    /// key order is alphabetical: an assertion on a rendered body has to read the
    /// value, not a substring of the text.
    fn rendered(exec: &ArExec, d: &Dispatch<'_>) -> (String, serde_json::Value) {
        let bytes = exec
            .render_request(d, CANONICAL)
            .expect("a renderable wire");
        let text = String::from_utf8(bytes.to_vec()).expect("utf-8 body");
        let value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{} body is not json: {text}\n{e}", d.wire_format.as_str()));
        (text, value)
    }

    /// The gate that remains: a provider-specific dialect has no shared
    /// shape, so no request reaches the socket and no body is sent in its
    /// place. Paired with `a_custom_wire_is_not_dispatchable` on the ar-server
    /// side.
    #[test]
    fn gates_a_custom_wire_before_any_dispatch() {
        // The gate that remains: a provider-specific dialect has no shared shape,
        // so no request reaches the socket and no OpenAI body is sent in its place.
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Custom, "m");
        assert!(matches!(
            exec.render_request(&d, CANONICAL),
            Err(ExecError::UnsupportedWire(WireFormat::Custom))
        ));
    }

    /// Chat Completions spells the reasoning effort `reasoning_effort` — the
    /// field OpenAI itself documents and the one strict OpenAI-compatible
    /// upstreams accept. The canonical body already carries that name, so the
    /// OpenAI arm forwards it untouched; the `reasoning` object is the
    /// Responses envelope and never reaches this wire.
    #[test]
    fn passes_reasoning_effort_through_on_the_openai_wire() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "m");
        let body = br#"{"model":"m","messages":[],"stream":false,
            "reasoning_effort":"medium"}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(value["reasoning_effort"], "medium", "{value}");
        assert!(value.get("reasoning").is_none(), "{value}");
    }

    /// A client that sends the Responses envelope — Codex does, with `summary`
    /// beside `effort` — has the effort folded onto `reasoning_effort` and the
    /// envelope members this wire does not read dropped, so a strict
    /// upstream never sees the `reasoning` parameter it would 400 on.
    #[test]
    fn folds_the_reasoning_envelope_into_reasoning_effort() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "m");
        let body = br#"{"model":"m","messages":[],"stream":false,
            "reasoning":{"effort":"high","summary":"auto"}}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(value["reasoning_effort"], "high", "{value}");
        assert!(value.get("reasoning").is_none(), "{value}");
    }

    /// An explicit `reasoning_effort` wins over `reasoning.effort` — the same
    /// precedence the reference's effort readers use — while the envelope's
    /// unread members still leave.
    #[test]
    fn keeps_an_explicit_reasoning_effort_over_the_envelopes_effort() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "m");
        let body = br#"{"model":"m","messages":[],"stream":false,
            "reasoning_effort":"low",
            "reasoning":{"effort":"high","summary":"auto"}}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(value["reasoning_effort"], "low", "{value}");
        assert!(value.get("reasoning").is_none(), "{value}");
    }

    /// Envelope members that are provider extensions — OpenRouter's
    /// `max_tokens`/`exclude` — are not this wire's to drop: they stay on the
    /// `reasoning` object for a compatible upstream to honour, and a strict
    /// one that rejects the parameter is handled by the attempt loop's
    /// field-downgrade retry.
    #[test]
    fn keeps_reasoning_extension_members_on_the_envelope() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "m");
        let body = br#"{"model":"m","messages":[],"stream":false,
            "reasoning":{"effort":"high","max_tokens":2000,"exclude":true}}"#;

        let bytes = exec.render_request(&d, body).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert_eq!(value["reasoning_effort"], "high", "{value}");
        assert_eq!(value["reasoning"]["max_tokens"], 2000, "{value}");
        assert_eq!(value["reasoning"]["exclude"], true, "{value}");
        assert!(value["reasoning"].get("effort").is_none(), "{value}");
    }

    /// A body with no reasoning control is forwarded unchanged: there is
    /// nothing to fold, and inventing a `reasoning` or `reasoning_effort`
    /// field would be a request the caller never wrote.
    #[test]
    fn leaves_a_body_with_no_reasoning_control_alone() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "m");

        let bytes = exec.render_request(&d, CANONICAL).expect("rendered");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");

        assert!(value.get("reasoning").is_none(), "{value}");
        assert!(value.get("reasoning_effort").is_none(), "{value}");
    }

    #[test]
    fn maps_every_named_registry_wire_to_a_renderer() {
        // The unblock, asserted on the mapping rather than on a count: every
        // dialect the registry names except `custom` has one.
        for format in [
            WireFormat::Openai,
            WireFormat::Anthropic,
            WireFormat::OpenaiResponses,
            WireFormat::Gemini,
            WireFormat::Antigravity,
            WireFormat::Cursor,
            WireFormat::Clova,
            WireFormat::Kiro,
        ] {
            assert!(
                outbound_wire(format).is_some(),
                "{format:?} has no renderer"
            );
        }
        assert_eq!(
            outbound_wire(WireFormat::Custom),
            None,
            "custom has no renderer"
        );
    }

    #[test]
    fn maps_each_registry_wire_to_the_renderer_named_for_that_wire() {
        // The two enums can drift — `ar-registry` is a catalog label set and
        // `OutboundWire` is a "can this build send it" set — so the pairing is
        // asserted per variant rather than assumed. A new `ar-registry` label with
        // no renderer fails the first test; a wrong pairing fails this one.
        // `Custom` is included and asserted `None`, so an added variant cannot
        // silently become dispatchable.
        let pairs = [
            (WireFormat::Openai, OutboundWire::Openai),
            (WireFormat::Anthropic, OutboundWire::Claude),
            (WireFormat::OpenaiResponses, OutboundWire::Responses),
            (WireFormat::Gemini, OutboundWire::Gemini),
            (WireFormat::Antigravity, OutboundWire::Antigravity),
            (WireFormat::Cursor, OutboundWire::Cursor),
            (WireFormat::Clova, OutboundWire::Clova),
            (WireFormat::Kiro, OutboundWire::Kiro),
            (WireFormat::Bedrock, OutboundWire::Bedrock),
            (WireFormat::Gitlab, OutboundWire::Gitlab),
        ];
        for (format, wire) in pairs {
            assert_eq!(
                outbound_wire(format),
                Some(wire),
                "{format:?} is wired wrong"
            );
        }
        assert_eq!(
            outbound_wire(WireFormat::Custom),
            None,
            "custom has no renderer"
        );
    }

    /// The default path must not move: same bytes, same model rewrite. Asserted
    /// against `rewrite_model` rather than against a golden string, so the
    /// delegation is what is under test.
    #[test]
    fn unwraps_a_cline_envelope_to_the_inner_completion() {
        // The gateway skin: `{"success":true,"data":{<completion>}}`. The
        // inner object is the answer the client and the usage reader need.
        let inner = unwrap_cline(
            br#"{"success":true,"data":{"id":"c1","choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":3}}}"#,
        )
        .expect("an envelope");
        let inner = inner.expect("success");
        let value: serde_json::Value = serde_json::from_slice(&inner).expect("inner is json");
        assert_eq!(value["choices"][0]["message"]["content"], "hi");
        assert_eq!(value["usage"]["prompt_tokens"], 3);
        assert!(value.get("success").is_none(), "the skin stayed on");
    }

    #[test]
    fn refuses_a_cline_envelope_that_reported_failure() {
        let verdict =
            unwrap_cline(br#"{"success":false,"data":{"error":{"code":503,"message":"busy"}}}"#)
                .expect("an envelope");
        assert_eq!(verdict.expect_err("a failure").as_u16(), 503);
    }

    #[test]
    fn a_refused_envelope_with_no_usable_code_is_a_502() {
        let verdict =
            unwrap_cline(br#"{"success":false,"data":{"error":"nope"}}"#).expect("an envelope");
        assert_eq!(verdict.expect_err("a failure").as_u16(), 502);
    }

    #[test]
    fn reads_the_upstream_status_a_cline_error_string_embeds() {
        // Measured 2026-12-19: when the *upstream* fails, the gateway answers
        // HTTP 500 with `{"error":"inference request failed: … status 429:
        // {…}","success":false}` — no `data` member at all. The provider's own
        // status is the only verdict in the body, and it must reach the
        // router's classifier or a saturated upstream reads as a broken one.
        let verdict = unwrap_cline(
            br#"{"error":"inference request failed: failed to invoke model 'z-ai/glm-5.3:free' from Openrouter: request failed with status 429: {\"error\":{\"code\":429,\"metadata\":{}}}","success":false}"#,
        )
        .expect("an envelope");
        assert_eq!(verdict.expect_err("a failure").as_u16(), 429);
    }

    #[test]
    fn an_upstream_failure_envelope_without_a_status_is_a_502() {
        let verdict = unwrap_cline(
            br#"{"error":"inference request failed: gateway exploded","success":false}"#,
        )
        .expect("an envelope");
        assert_eq!(verdict.expect_err("a failure").as_u16(), 502);
    }

    #[test]
    fn reads_the_retry_after_a_cline_envelope_embeds() {
        // The gateway flattens the upstream's Retry-After into the body; the
        // router honours it only if somebody hands it over.
        let body = br#"{"error":"upstream said status 429: {\"retry_after_seconds\":5,\"retry_after_seconds_raw\":5}","success":false}"#;
        assert_eq!(
            cline_retry_after(body),
            Some(Duration::from_secs(5)),
            "the upstream's own hint survives the flattening"
        );
        assert_eq!(cline_retry_after(br#"{"success":false}"#), None);
    }

    #[test]
    fn reads_the_status_off_a_non_2xx_cline_failure_body() {
        // Cline's upstream failures arrive as HTTP 500, so they never reach
        // `unwrap_cline` — the executor's non-2xx arm calls this instead, on
        // the same envelope, and must land on the same 429.
        let body = br#"{"error":"inference request failed: request failed with status 429: {\"retry_after_seconds\":5}","success":false}"#;
        assert_eq!(
            cline_failure_status(body).map(|s| s.as_u16()),
            Some(429)
        );
        // Not an envelope, or a success envelope: the caller keeps the status
        // the socket reported — the direct-402 insufficient_credits body is
        // exactly this case.
        assert_eq!(cline_failure_status(br#"{"error":{"code":"insufficient_credits"}}"#), None);
        assert_eq!(
            cline_failure_status(br#"{"success":true,"data":{"choices":[]}}"#),
            None
        );
        // A `success:false` envelope that names no status also keeps the
        // socket's verdict: the measured 404 model-not-supported body must
        // not be relabelled a 502 by the non-2xx arm.
        assert_eq!(
            cline_failure_status(br#"{"error":"model not supported","success":false}"#),
            None
        );
    }

    #[test]
    fn a_bare_completion_is_not_an_envelope() {
        // A gateway that stops wrapping degrades to a relay, not a refusal.
        assert_eq!(
            unwrap_cline(br#"{"choices":[{"message":{"content":"hi"}}]}"#),
            None
        );
    }

    /// The default path must not move: same model rewrite. The one router-owned
    /// addition is the usage ask on a streaming chat request, so the delegation
    /// is asserted against `rewrite_model` with that one member added, rather
    /// than against a golden string.
    #[test]
    fn leaves_the_openai_wire_byte_identical_apart_from_the_usage_ask() {
        let exec = ArExec::new().unwrap();
        let d = dispatch_shape(WireFormat::Openai, "llama-3.3-70b");
        let rewritten = rewrite_model(CANONICAL, "llama-3.3-70b").expect("rewrite");
        let rewritten: serde_json::Value = serde_json::from_slice(&rewritten).expect("json");
        let mut expected = rewritten.as_object().expect("object").clone();
        expected.insert(
            "stream_options".to_owned(),
            serde_json::json!({ "include_usage": true }),
        );

        let got = exec.render_request(&d, CANONICAL).expect("rendered");
        let got: serde_json::Value = serde_json::from_slice(&got).expect("json");

        assert_eq!(got.as_object().expect("object"), &expected, "{got}");
    }

    /// One dispatch test per newly-unblocked provider family, asserting the
    /// rendered body carries that wire's own dialect rather than a renamed
    /// OpenAI one — the defect the old OpenAI-only gate prevented, with the gate
    /// moved to "has a renderer". Each reads the parsed value rather than a
    /// substring of the text, because `serde_json::Map` is a `BTreeMap` here and
    /// the serialised key order is alphabetical.
    ///
    /// The dispatch bundle every test below builds carries the provider's own
    /// model, so a body reaching the wire with the caller's combo id is a defect
    /// the first assertion in each test is there to catch.
    #[test]
    fn dispatch_shape_borrows_its_model_and_its_header_map_is_static() {
        // Both halves of the test helper's signature: the bundle is `Dispatch<'a>`
        // over `model`, while the empty header map outlives every call. A
        // `&BTreeMap::new()` temporary here would not.
        let d = dispatch_shape(WireFormat::Anthropic, "m");
        assert_eq!(d.upstream_model, "m");
        assert!(d.headers.is_empty());
    }

    #[test]
    fn dispatches_a_claude_wire_provider_in_the_anthropic_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Anthropic, "claude-sonnet-4-5"),
        );
        assert_eq!(
            value["model"], "claude-sonnet-4-5",
            "the provider's spelling wins: {body}"
        );
        // The system turn left the message array for the top-level block, and
        // `max_tokens` is Anthropic's *required* field rather than an option.
        assert_eq!(value["system"][0]["text"], "be terse", "{body}");
        assert_eq!(value["max_tokens"], 64, "{body}");
    }

    #[test]
    fn dispatches_a_responses_wire_provider_in_the_responses_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::OpenaiResponses, "gpt-5.4"),
        );
        assert_eq!(value["instructions"], "be terse", "{body}");
        assert_eq!(value["max_output_tokens"], 64, "{body}");
        assert!(
            value.get("messages").is_none(),
            "not a chat-completions body: {body}"
        );
    }

    #[test]
    fn dispatches_a_gemini_wire_provider_in_the_gemini_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Gemini, "gemini-3-pro"),
        );
        assert_eq!(
            value["systemInstruction"]["parts"][0]["text"], "be terse",
            "{body}"
        );
        assert_eq!(value["generationConfig"]["maxOutputTokens"], 64, "{body}");
        assert!(
            value.get("messages").is_none(),
            "not a chat-completions body: {body}"
        );
    }

    #[test]
    fn dispatches_an_antigravity_wire_provider_with_the_gemini_body() {
        let exec = ArExec::new().unwrap();
        assert_eq!(
            rendered(
                &exec,
                &dispatch_shape(WireFormat::Antigravity, "gemini-3-pro")
            ),
            rendered(&exec, &dispatch_shape(WireFormat::Gemini, "gemini-3-pro")),
        );
    }

    #[test]
    fn dispatches_a_cursor_wire_provider_in_the_cursor_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Cursor, "cursor-small"),
        );
        assert_eq!(
            value["messages"][0]["content"], "[System Instructions]\nbe terse",
            "{body}"
        );
        assert!(
            value.get("system").is_none(),
            "cursor has no system field: {body}"
        );
    }

    #[test]
    fn dispatches_a_clova_wire_provider_in_the_clova_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Clova, "HCX-005"),
        );
        assert_eq!(value["maxTokens"], 64, "{body}");
        assert!(
            value.get("max_tokens").is_none(),
            "the openai spelling is not a clova key: {body}"
        );
    }

    #[test]
    fn dispatches_a_kiro_wire_provider_in_the_kiro_dialect() {
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Kiro, "claude-sonnet-4-5"),
        );
        let current = &value["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(current["modelId"], "claude-sonnet-4-5", "{body}");
        assert!(
            value.get("messages").is_none(),
            "kiro has no messages array: {body}"
        );
    }

    #[test]
    fn leaves_the_caller_model_alone_when_the_provider_declares_none() {
        // A misconfigured mapping must stay visible rather than be papered over
        // with an invented model name.
        let (body, value) = rendered(
            &ArExec::new().unwrap(),
            &dispatch_shape(WireFormat::Anthropic, ""),
        );
        assert_eq!(value["model"], "auto", "{body}");
    }

    /// The OpenAI arm reports this from `rewrite_model`; the others only get it
    /// from the check `render_request` does before deserializing, so both arms
    /// have to agree or a caller reading `ExecError` has to know which renderer
    /// ran. The model is non-empty on every row, because `rewrite_model` returns
    /// a body with no `upstream_model` unchanged and never parses it — that
    /// short-circuit is the pre-existing OpenAI behaviour, kept byte-identical.
    #[test]
    fn reports_a_canonical_body_that_is_not_an_object() {
        let exec = ArExec::new().unwrap();
        for dialect in [
            WireFormat::Openai,
            WireFormat::Anthropic,
            WireFormat::Gemini,
        ] {
            let d = dispatch_shape(dialect, "m-1");
            let err = exec
                .render_request(&d, b"[1,2]")
                .expect_err("not an object is refused");
            assert!(
                matches!(err, ExecError::NotAnObject),
                "{dialect:?} named {err:?} for a json array"
            );
            let err = exec
                .render_request(&d, b"\"a string\"")
                .expect_err("not an object is refused");
            assert!(
                matches!(err, ExecError::NotAnObject),
                "{dialect:?} named {err:?} for a json string"
            );
        }
    }

    /// Every arm refuses a body it cannot parse, and every arm names the refusal
    /// the same way: the OpenAI arm delegates to `rewrite_model` while the others
    /// read the body here, so this is two implementations of one rule.
    #[test]
    fn reports_a_canonical_body_that_is_not_json() {
        let exec = ArExec::new().unwrap();
        // The model is non-empty throughout, because `rewrite_model` hands a body
        // with no `upstream_model` straight back without parsing it — that
        // short-circuit is the pre-existing OpenAI behaviour, kept byte-identical.
        for dialect in [
            WireFormat::Openai,
            WireFormat::Anthropic,
            WireFormat::Gemini,
        ] {
            let d = dispatch_shape(dialect, "m-1");
            for body in [&b"{"[..], &b"not json"[..]] {
                let err = exec
                    .render_request(&d, body)
                    .expect_err("a body this build cannot read is refused, not forwarded");
                assert!(
                    matches!(err, ExecError::Encode(_)),
                    "{dialect:?} on {body:?}: {err:?}"
                );
            }
        }
    }

    #[test]
    fn caps_stream_start_budget_at_provider_cap() {
        assert_eq!(start_timeout(true, None, None), STREAM_START_TIMEOUT_CAP);
    }

    #[test]
    fn uses_base_start_budget_when_not_streaming() {
        assert_eq!(start_timeout(false, None, None), BASE_START_TIMEOUT);
    }

    #[test]
    fn raises_stream_start_budget_for_a_provider_that_needs_it() {
        // `nvidia/z-ai/glm-5.3-flash` has measured first bytes at 198 s, 278 s
        // and 287 s, so the build-wide 110 s cap cannot serve it at all.
        let cap = Duration::from_secs(600);
        assert_eq!(start_timeout(true, Some(cap), None), cap);
    }

    #[test]
    fn a_provider_cap_below_the_build_wide_cap_does_not_lower_it() {
        // The build-wide cap is the floor every provider was measured to need,
        // so a smaller configured number is a mistake, not a tighter budget.
        let cap = Duration::from_secs(30);
        assert_eq!(
            start_timeout(true, Some(cap), None),
            STREAM_START_TIMEOUT_CAP
        );
    }

    #[test]
    fn a_provider_cap_does_not_affect_a_non_streamed_dispatch() {
        let cap = Duration::from_secs(600);
        assert_eq!(start_timeout(false, Some(cap), None), BASE_START_TIMEOUT);
    }

    #[test]
    fn the_remaining_budget_bounds_an_attempt() {
        // The model deadline is enforced around the whole attempt loop, so an
        // attempt allowed to wait longer than the remaining budget would spend
        // all of it on one target and never reach the chain's fallback.
        let cap = Duration::from_secs(600);
        let left = Duration::from_secs(20);
        assert_eq!(start_timeout(true, Some(cap), Some(left)), left);
    }

    #[test]
    fn a_spent_budget_bounds_an_attempt_to_nothing() {
        // A budget already spent is no budget: the attempt is abandoned at
        // once, which is what lets the loop move to the next target.
        let cap = Duration::from_secs(600);
        let left = Duration::ZERO;
        assert_eq!(start_timeout(true, Some(cap), Some(left)), Duration::ZERO);
    }

    #[test]
    fn a_non_streamed_dispatch_is_still_bounded_by_the_remaining_budget() {
        // The base budget is 600 s, but the request's own deadline still
        // applies: a deadline that has already passed must not be spent.
        let left = Duration::from_secs(5);
        assert_eq!(start_timeout(false, None, Some(left)), left);
    }

    #[test]
    fn parses_delta_seconds_when_header_present() {
        assert_eq!(
            parse_retry_after(Some("30"), SystemTime::UNIX_EPOCH),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn caps_delta_seconds_at_24h() {
        assert_eq!(
            parse_retry_after(Some("999999"), SystemTime::UNIX_EPOCH),
            Some(MAX_RETRY_AFTER)
        );
    }

    #[test]
    fn returns_none_when_header_absent() {
        assert!(parse_retry_after(None, SystemTime::UNIX_EPOCH).is_none());
    }

    #[test]
    fn returns_none_when_header_blank() {
        assert!(parse_retry_after(Some("  "), SystemTime::UNIX_EPOCH).is_none());
    }

    #[test]
    fn returns_none_when_delta_seconds_zero() {
        assert!(parse_retry_after(Some("0"), SystemTime::UNIX_EPOCH).is_none());
    }

    #[test]
    fn returns_none_when_delta_seconds_unit_suffixed() {
        assert!(parse_retry_after(Some("30s"), SystemTime::UNIX_EPOCH).is_none());
    }

    #[test]
    fn returns_none_when_http_date_in_past() {
        // 2033-03-05, well after the RFC 3339 date below, so the delta is
        // negative and no wait is invented.
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        assert!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT"), now).is_none(),
            "a date already in the past yields no delay"
        );
    }

    #[test]
    fn parses_http_date_when_within_cap() {
        // 10 minutes after the epoch: the HTTP-date branch, under the 24h cap.
        let now = SystemTime::UNIX_EPOCH;
        assert_eq!(
            parse_retry_after(Some("Thu, 01 Jan 1970 00:10:00 GMT"), now),
            Some(Duration::from_secs(600))
        );
    }

    #[test]
    fn caps_http_date_at_24h() {
        // 2015 is 45 years after the epoch, so the cap -- not the date -- decides.
        let now = SystemTime::UNIX_EPOCH;
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT"), now),
            Some(MAX_RETRY_AFTER)
        );
    }

    #[test]
    fn returns_none_when_header_not_a_retry_after_form() {
        assert!(parse_retry_after(Some("soon"), SystemTime::UNIX_EPOCH).is_none());
    }

    #[tokio::test]
    async fn refuses_post_chat_on_a_wire_with_no_renderer() {
        let exec = ArExec::new().unwrap();
        let mut def = provider("ANTHROPIC_API_KEY");
        def.wire_format = WireFormat::Custom;
        let chat = CanonicalChat {
            model: "m".into(),
            messages: vec![],
            temperature: None,
            max_tokens: None,
            stream: true,
            tools: Vec::new(),
            tool_choice: None,
            reasoning_effort: None,
        };

        let err = exec
            .post_chat(&chat, &def, &Secret::new("sk-x"), &CancellationToken::new())
            .await
            .err();
        assert!(matches!(
            err,
            Some(ExecError::UnsupportedWire(WireFormat::Custom))
        ));
    }
}
