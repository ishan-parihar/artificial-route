//! The HTTP executor: canonical request → provider wire → [`Upstream`].
//!
//! This used to be a second implementation of `ar-exec`. It is now a thin
//! adapter: [`HttpExec`] holds the provider table and the `ar_exec::ArExec`
//! client, and every request goes through the `ar-exec` core — the wire gate, the
//! header merge, the response-start budget, the abort race and the model rewrite
//! all live there exactly once. What stays here is the part that is *not*
//! dispatch: which provider id maps to which base URL and key, and the
//! translation from `ar_exec`'s [`ar_exec::ExecError`] to the
//! [`ar_route::ExecError`] the router's trait demands.
//!
//! One rule is hardcoded here: a non-2xx is a verdict the router has to see,
//! not an executor failure, so it is never an error at this layer. `ar-exec`
//! hands back the live response whatever its status,
//! [`ar_exec::ChatStream::into_failure`] reads the bounded body, and the router
//! classifies it through `ar_route::attempt_loop`. A provider that says 429 and
//! one that says 400 must reach the router differently, and only the router
//! knows the difference.
//!
//! # The request direction
//!
//! Closed: a canonical body reaches every named wire in that wire's own shape.
//! [`ar_exec::ArExec::render_request`] does the rendering and
//! [`ar_exec::outbound_wire`] is the one mapping from a registry label to a
//! renderer, so the API-key branch in [`HttpExec`] renders there rather than
//! handing raw canonical bytes to the core — one render, one POST. The OAuth
//! branch hands `oauth::Connection::dispatch` the canonical bytes and lets it
//! render, since that function re-posts the same body on a 401 rotation.
//!
//! # The response direction
//!
//! Not closed, and not presented as closed. The relay hands the client's bytes
//! through in the *provider's* framing, so a Claude-dialect client receives
//! Gemini SSE when the router picked a Gemini provider. The two non-streaming
//! envelopes built for that job are `ar_translate::to_anthropic_response` and
//! `ar_translate::to_responses_response`, and `ar_translate::missing_pairs` names
//! every remaining re-framing cell with its reason. The one response shape this
//! layer owns sits one level down: a gateway's private envelope
//! ([`ar_exec::unwrap_cline`]), stripped per provider row before the router
//! ever sees the body.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use ar_config::OpenAiChatCapabilities;
use ar_registry::WireFormat;
use ar_route::{
    ArExec as ArRouteExec, CanonicalRequest, ExecError, MediaReply, ProviderId, Upstream,
};
use axum::http::StatusCode;
use bytes::Bytes;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use ar_exec::Dispatch;
use ar_exec::oauth::{
    Connected, Connection, HttpRefresher, OAuthKind, OAuthToken, Refresher, RotationPool, Session,
};

/// One configured upstream provider's OAuth credentials, resolved and ready.
///
/// Holds two bearer strings, so it is **not** `Debug`-derived even though
/// [`ProviderConfig`] is: a derived `Debug` would put an access token in whatever
/// printed a provider. [`Debug`] here prints only whether a refresh path is
/// armed, which is the fact an operator diagnosing a 401 actually needs.
///
/// The token material is already decrypted when this is built — the credential
/// store's job, done once in `ar-server`'s config reader — so nothing here
/// reaches back into a database on the request path.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthAuth {
    /// Which provider, which carve-out table, and where to refresh.
    pub session: Session,
    access: String,
    refresh: String,
    expires_at: Option<u64>,
}

impl OAuthAuth {
    /// Builds a resolved session. `refresh` empty means "useable but not
    /// renewable", which is a legitimate state the doctor reports rather than an
    /// error.
    #[must_use]
    pub fn new(
        session: Session,
        access: impl Into<String>,
        refresh: impl Into<String>,
        expires_at: Option<u64>,
    ) -> Self {
        Self {
            session,
            access: access.into(),
            refresh: refresh.into(),
            expires_at,
        }
    }

    /// Whether this session can renew: a refresh token *and* an endpoint.
    #[must_use]
    pub fn can_refresh(&self) -> bool {
        self.session.can_refresh(&self.token())
    }

    /// Whether this session can authenticate at all.
    ///
    /// An empty access token is the difference between a session and a hole, and
    /// `ProviderConfig::is_dispatchable` asks this rather than discovering it at
    /// the socket.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        !self.access.trim().is_empty()
    }

    /// The token `ar-exec` connects with.
    #[must_use]
    pub fn token(&self) -> OAuthToken {
        let mut token = OAuthToken::new(ar_config::Secret::new(&self.access));
        if !self.refresh.trim().is_empty() {
            token = token.with_refresh(ar_config::Secret::new(&self.refresh));
        }
        // A config-declared `expires_at` wins; failing that, a JWT-shaped seed
        // carries its own `exp`, which is what lets an env-seeded session
        // refresh proactively instead of spending one doomed dispatch per
        // restart on the upstream's 401.
        let expiry = self
            .expires_at
            .or_else(|| ar_exec::oauth::jwt_exp_unix(&self.access));
        if let Some(at) = expiry {
            token = token.with_expiry(at);
        }
        token
    }
}

impl std::fmt::Debug for OAuthAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthAuth")
            .field("provider", &self.session.provider())
            .field("kind", &self.session.kind())
            .field("access", &self.access.trim().is_empty().to_string())
            .field("can_refresh", &self.can_refresh())
            .finish_non_exhaustive()
    }
}

/// One credential's cycling state.
///
/// Deliberately not the router's `Resilience` table: that one is keyed by
/// target and answers "is this provider's model cooling"; this one is indexed
/// beside the credential list and answers "which credential serves this
/// provider right now". Two questions, two tables, one truth each.
#[derive(Clone, Copy, Debug, Default)]
struct KeySlot {
    /// When this credential becomes usable again; `None` is usable now.
    blocked_until: Option<std::time::Instant>,
    /// Consecutive auth refusals (401/403). The lockout doubles per strike,
    /// so a dead key is probed geometrically less often, not forgotten.
    auth_strikes: u16,
    /// Consecutive throttles (429). Exponential backoff when Retry-After is absent.
    throttle_strikes: u16,
    /// Consecutive capacity refusals (5xx). A per-account queue-full is the
    /// credential's problem even though the status looks like the
    /// endpoint's, so the key cools on its own short ladder.
    capacity_strikes: u16,
    /// Consecutive spent-allowance refusals (402). Quota windows are
    /// measured in hours, so this ladder starts far above the throttle's.
    quota_strikes: u16,
    /// Number of concurrent requests currently in flight on this key.
    in_flight: u32,
    /// Exponential weighted moving average latency (ms) for this key.
    latency_ewma_ms: Option<f64>,
}

/// The rotating cursor over one provider's credential list.
///
/// Rounds-robin rather than "first non-cooling": a sticky `position()` hands
/// every request to account #1 until it throttles, provoking the rate-limit
/// storms the rotation is meant to prevent. "Dynamic round robin of the
/// accounts within each provider" is the contract this cursor implements.
#[derive(Clone, Copy, Debug, Default)]
struct KeyCursor {
    /// Index of the credential that served the last dispatch; `None` before
    /// the first pick, so the rotation starts at the top of the list.
    last: Option<usize>,
}

/// A throttle with no `Retry-After` cools the credential the same three
/// seconds the router cools the target it serves: the two tables agree on
/// the default, or the credential comes back before the target it would
/// dispatch for does.
const KEY_THROTTLE: std::time::Duration = std::time::Duration::from_secs(3);
const KEY_THROTTLE_CAP: std::time::Duration = std::time::Duration::from_secs(120);

/// A 5xx capacity refusal cools the credential on its own ladder: long
/// enough for a per-account queue to drain, short enough that a transient
/// blip does not sideline the key. Doubles per consecutive strike, capped —
/// the same shape as the throttle ladder, at capacity scale.
const KEY_CAPACITY: std::time::Duration = std::time::Duration::from_secs(60);
const KEY_CAPACITY_CAP: std::time::Duration = std::time::Duration::from_secs(600);

/// A spent allowance (402) cools the credential on a quota scale: provider
/// quota windows are usually hours, so the ladder starts at fifteen minutes
/// and caps at six hours, honouring `Retry-After` when one is sent.
const KEY_QUOTA: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const KEY_QUOTA_CAP: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// An RAII stream wrapper that releases the provider key's in-flight counter on drop.
struct KeyReleaseStream<S> {
    inner: S,
    cfg: ProviderConfig,
    key: usize,
}

impl<S: futures::Stream<Item = Bytes> + Send + Unpin> futures::Stream for KeyReleaseStream<S> {
    type Item = Bytes;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Bytes>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl<S> Drop for KeyReleaseStream<S> {
    fn drop(&mut self) {
        self.cfg.release_key(self.key);
    }
}

/// The base lockout for an auth refusal, doubling per strike and capped at
/// thirty minutes — the same shape as `ar_route`'s lockout ladder, kept
/// local so the credential layer owns its own ceiling in one place.
const KEY_LOCKOUT_BASE: std::time::Duration = std::time::Duration::from_secs(30);
const KEY_LOCKOUT_CAP: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// One configured upstream provider.
///
/// `Copy`-shaped metadata with a borrowed dispatch bundle at call time: the
/// router reads the routing signals, `ar-exec` reads the wire fields, and
/// neither reads the other's.
#[derive(Clone, Debug)]
pub struct ProviderConfig {
    /// Provider identity used for routing, cooldowns and metrics labels.
    pub id: ProviderId,
    /// Base URL without a trailing slash, e.g. `https://api.openai.com/v1`.
    pub base_url: String,
    /// Endpoint this provider POSTs to instead of the wire's own path: an
    /// absolute path joined onto [`Self::base_url`], or an absolute URL.
    ///
    /// `None` — every compiled-in entry — keeps `/chat/completions` (or the
    /// wire's member path). `Some` is how a file-declared provider serves a
    /// non-chat endpoint: the client's JSON is still relayed by the wire's
    /// renderer — byte-identical for the OpenAI dialect, with the `model`
    /// field rewritten — only the URL changes. A decisions-style endpoint
    /// (`/api/alpha/decisions`, `/v1/systemone`) is reachable this way without
    /// a second wire.
    pub endpoint: Option<String>,
    /// Bearer credentials this provider dispatches under, in try order. The
    /// first is the `key:` the config names; the rest are its `keys:` extras.
    /// An empty string means no auth header (a keyless provider), and each
    /// entry cools on its own — a throttled or refused credential moves
    /// traffic to the next rather than cooling the whole provider.
    pub api_keys: Vec<String>,
    /// Config names those `api_keys` resolved from, in the same try order.
    ///
    /// Names, not secrets: the `key:` / `keys:` / `key_ref:` spellings, which
    /// are what two providers sharing one credential have in common. Sealing
    /// the resolved list inside [`Self::api_keys`] meant nothing above the
    /// credential layer could tell that `experiential-labs` and
    /// `exp-systemone` are the same account — the fact a shared billing pool
    /// needs.
    ///
    /// Parallel to [`Self::api_keys`] by construction, so a caller can zip
    /// them without a second lookup. Empty for the constructors that resolve
    /// no name (`ProviderConfig::new`, the bench builders), where "unknown"
    /// is the conservative answer for pool derivation.
    pub key_names: Vec<String>,
    /// One slot per [`Self::api_keys`] entry: the cycling state a dispatch
    /// reads and the response charges. `Arc` because the row is cloned into
    /// the by-id table and both copies must observe the same cooldowns.
    key_state: std::sync::Arc<std::sync::Mutex<Vec<KeySlot>>>,
    /// The rotating credential cursor, shared with `key_state` for the same
    /// reason: every clone of this row must advance one rotation, not its own.
    key_cursor: std::sync::Arc<std::sync::Mutex<KeyCursor>>,
    /// Model id as this provider spells it. The client-facing id may differ.
    pub upstream_model: String,
    /// Dialect this provider speaks.
    ///
    /// Defaults to [`WireFormat::Openai`], and any of the eight named dialects is
    /// dispatchable: `ar-exec` renders the canonical body into whichever one this
    /// says, so a provider discovered to speak Anthropic is posted a Messages
    /// body rather than refused. Only [`WireFormat::Custom`] has no renderer and
    /// stays undispatchable — a provider-specific dialect with no shared label is
    /// a shape this build has no transcription for, and sending it a renamed
    /// OpenAI body is the defect this gate exists to prevent.
    pub wire_format: WireFormat,
    /// USD per 1M input tokens, for `Strategy::CostOptimized`.
    pub input_usd_per_mtok: Option<f64>,
    /// `Strategy::Priority` order, lower is earlier.
    pub rank: u32,
    /// Relative share for `Strategy::Weighted`.
    pub weight: u32,
    /// Current quota window, when one is known. `None` sorts a candidate after
    /// every metered one rather than dropping it.
    pub quota: Option<ar_route::QuotaWindow>,
    /// Extra outbound headers, copied from the provider definition.
    ///
    /// Empty for every compiled-in provider; a file-declared one fills it.
    pub headers: BTreeMap<String, String>,
    /// OAuth credentials, when this provider authenticates by OAuth.
    ///
    /// `None` for every API-key provider, which is the overwhelming majority.
    /// `Some` means the dispatch goes through `ar_exec::oauth`'s grant-and-rotate
    /// path and `api_key` is never read.
    pub oauth: Option<OAuthAuth>,
    /// Whether the catalog labels this provider `authType: oauth`.
    ///
    /// A separate fact from [`Self::oauth`] because they answer different
    /// questions: `oauth` says "a session is configured", this says "one has to
    /// be". A provider labelled `oauth` with no session is still undispatchable —
    /// it has no way to authenticate — and without this flag nothing here could
    /// tell that apart from a keyless provider. Set from the registry entry by
    /// `ar-server`'s config reader.
    pub needs_oauth_executor: bool,
    /// Whether this dispatch rides the provider's anonymous free tier.
    ///
    /// The one mechanism that needs no credential *and* no OAuth executor, which
    /// is what makes it the escape hatch for a provider this build otherwise
    /// cannot authenticate (red-team R1's `kilocode`). When set, [`Self::api_key`
    /// ] already holds the gateway's constant anonymous token and
    /// [`Self::headers`] already carries its editor header, both written by the
    /// config reader from the session's `anonymous:` block.
    pub anonymous: bool,
    /// Whether this provider may take over a cut streamed reply. See `config.yaml`'s
    /// `continue_on_cut`; off unless the operator names the provider.
    pub continue_on_cut: bool,
    /// OpenAI chat request capability declarations keyed by provider-local model.
    ///
    /// Populated from `provider_settings.<id>.request_capabilities`; empty means
    /// the existing passthrough renderer applies.
    pub openai_chat_capabilities: BTreeMap<String, OpenAiChatCapabilities>,
    /// This provider's own streaming start budget, if it has one.
    ///
    /// Populated from `provider_settings.<id>.stream_start_timeout_secs`. `None`
    /// keeps the build-wide cap. It is a provider's **measured** time to first
    /// byte, so it can only raise that cap, never lower it.
    pub stream_start_timeout: Option<std::time::Duration>,
    /// The request's total time budget, when it has one.
    ///
    /// The model deadline is enforced around the whole attempt loop, so an
    /// attempt that could wait longer than this would spend the whole budget
    /// on one target and never reach the chain's fallback. The dispatch reads
    /// what is left of it and bounds the attempt's start timeout by that.
    pub deadline: Option<ar_route::Deadline>,
}

impl ProviderConfig {
    /// Builds a provider with no price, top rank and the OpenAI wire.
    #[must_use]
    pub fn new(id: ProviderId, base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::with_keys(id, base_url, vec![api_key.into()])
    }

    /// The multi-credential constructor. The list carries every key in try
    /// order and is never empty by construction — callers resolve at least
    /// the `key:` name, and a keyless provider passes one empty string.
    #[must_use]
    pub fn with_keys(id: ProviderId, base_url: impl Into<String>, api_keys: Vec<String>) -> Self {
        let state = vec![KeySlot::default(); api_keys.len()];
        Self {
            id,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            endpoint: None,
            api_keys,
            key_state: std::sync::Arc::new(std::sync::Mutex::new(state)),
            key_cursor: std::sync::Arc::new(std::sync::Mutex::new(KeyCursor::default())),
            upstream_model: String::new(),
            wire_format: WireFormat::Openai,
            input_usd_per_mtok: None,
            rank: 0,
            weight: 1,
            quota: None,
            headers: BTreeMap::new(),
            oauth: None,
            needs_oauth_executor: false,
            anonymous: false,
            continue_on_cut: false,
            openai_chat_capabilities: BTreeMap::new(),
            key_names: Vec::new(),
            stream_start_timeout: None,
            deadline: None,
        }
    }

    /// Sets the config names this provider's credentials resolved from.
    ///
    /// Names, not secrets — see [`Self::key_names`]. The only caller that sets
    /// them is the config reader, which is the only place that knows which
    /// `key:` / `keys:` / `key_ref:` a row pointed at.
    #[must_use]
    pub fn with_key_names(mut self, names: Vec<String>) -> Self {
        self.key_names = names;
        self
    }

    /// Sets model-scoped OpenAI chat request capabilities.
    #[must_use]
    pub fn with_openai_chat_capabilities(
        mut self,
        capabilities: BTreeMap<String, OpenAiChatCapabilities>,
    ) -> Self {
        self.openai_chat_capabilities = capabilities;
        self
    }

    /// Sets this provider's own streaming start budget.
    ///
    /// `None` keeps the build-wide cap. A set value is clamped up to that cap
    /// by the executor, so a number below it is a mistake rather than a tighter
    /// budget and does not need to be refused here.
    #[must_use]
    pub fn with_stream_start_timeout(mut self, timeout: Option<std::time::Duration>) -> Self {
        self.stream_start_timeout = timeout;
        self
    }

    /// Sets the request's total time budget, which bounds each attempt.
    ///
    /// `None` means no deadline was declared, and every attempt keeps its
    /// provider's own budget.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Option<ar_route::Deadline>) -> Self {
        self.deadline = deadline;
        self
    }

    /// Marks this provider as a valid continuation target for a cut stream.
    #[must_use]
    pub const fn with_continue_on_cut(mut self, on: bool) -> Self {
        self.continue_on_cut = on;
        self
    }

    /// Sets the provider-local model name.
    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.upstream_model = model.into();
        self
    }

    /// Sets the non-chat endpoint this provider posts to (see
    /// [`ProviderDef::endpoint`](ar_registry::ProviderDef::endpoint)); `None`
    /// restores the wire's own path.
    #[must_use]
    pub fn with_endpoint(mut self, endpoint: Option<String>) -> Self {
        self.endpoint = endpoint;
        self
    }

    /// Sets the input price in USD per 1M tokens.
    #[must_use]
    pub fn with_price(mut self, usd_per_mtok: f64) -> Self {
        self.input_usd_per_mtok = Some(usd_per_mtok);
        self
    }

    /// Sets the `Strategy::Priority` rank.
    #[must_use]
    pub fn with_rank(mut self, rank: u32) -> Self {
        self.rank = rank;
        self
    }

    /// Sets the `Strategy::Weighted` share.
    #[must_use]
    pub fn with_weight(mut self, weight: u32) -> Self {
        self.weight = weight.max(1);
        self
    }

    /// Attaches a quota window.
    #[must_use]
    pub fn with_quota(mut self, quota: ar_route::QuotaWindow) -> Self {
        self.quota = Some(quota);
        self
    }

    /// Sets the wire dialect.
    ///
    /// Anything but [`WireFormat::Custom`] dispatches — see
    /// [`ProviderConfig::wire_format`].
    #[must_use]
    pub fn with_wire_format(mut self, wire_format: WireFormat) -> Self {
        self.wire_format = wire_format;
        self
    }

    /// Sets the extra outbound headers.
    #[must_use]
    pub fn with_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.headers = headers;
        self
    }

    /// Attaches resolved OAuth credentials.
    #[must_use]
    pub fn with_oauth(mut self, oauth: OAuthAuth) -> Self {
        self.oauth = Some(oauth);
        self
    }

    /// Records that the catalog labels this provider `authType: oauth`.
    #[must_use]
    pub fn with_needs_oauth_executor(mut self, needs: bool) -> Self {
        self.needs_oauth_executor = needs;
        self
    }

    /// Records that this provider dispatches on its anonymous free tier.
    #[must_use]
    pub fn with_anonymous(mut self, anonymous: bool) -> Self {
        self.anonymous = anonymous;
        self
    }

    /// The OAuth executor this provider's id permits, if any.
    ///
    /// The single place "can this build authenticate that provider at all" is
    /// answered. [`Self::is_dispatchable`] and `HttpExec::new` both ask it rather
    /// than each spelling the rule: a provider that is undispatchable but still
    /// gets a live connection is the silent known-listing F-CRIT-1 is about.
    #[must_use]
    pub fn oauth_executor(&self) -> Option<OAuthKind> {
        OAuthKind::parse(self.id.as_str())
    }

    /// Whether this build can actually POST to this provider.
    ///
    /// Checked at config-build time so an unspeakable provider never enters a
    /// candidate list and never burns one of the three attempt slots on a
    /// guaranteed wrong-wire request.
    ///
    /// The wire gate is [`ar_exec::outbound_wire`]: a dialect this build has no
    /// renderer for is refused here, and a dialect it does is rendered into by
    /// `ar-exec`. The predicate is asked rather than re-derived here, so the
    /// config-time answer and the dispatch-time gate cannot disagree — that
    /// disagreement is what put a dispatchable-looking provider in a candidate
    /// list and then failed it at the socket.
    ///
    /// An OAuth session is a second gate. A provider the catalog labels `oauth`
    /// with no executor in this build has **no** way to authenticate, so admitting
    /// it would send the `api_key` — an empty string for a session that has none
    /// — as a bearer and report the provider's own 401 as a transport failure.
    /// Red-team R1's `kilocode` is exactly that case and must stay out of every
    /// candidate list until its mechanism is understood.
    #[must_use]
    pub fn is_dispatchable(&self) -> bool {
        if ar_exec::outbound_wire(self.wire_format).is_none() {
            return false;
        }
        // The free tier answers before the OAuth gate is consulted: it carries a
        // constant credential of its own, so there is no session to be missing
        // and no executor that could be required. Without this arm the only
        // mechanism a provider needs no account for is also the only one this
        // build refuses, which is the whole of R1's `kilocode`.
        if self.anonymous {
            return true;
        }
        match &self.oauth {
            Some(auth) => {
                auth.is_usable()
                    && self
                        .oauth_executor()
                        .is_some_and(|kind| auth.session.kind() == kind)
            }
            // No session declared. A pasted access token in `keys:` still works
            // and simply cannot renew — unless the catalog says this provider needs
            // an OAuth executor, which is the case no fallback can paper over.
            None => !(self.needs_oauth_executor && self.oauth_executor().is_none()),
        }
    }

    /// The `ar-exec` dispatch bundle for this provider, borrowed.
    ///
    /// `pub(crate)` rather than private so a dispatch test can render the same
    /// bundle production posts through. Re-deriving it from this struct's public
    /// fields would be a second place to forget a field, and a test that rebuilt
    /// it would pass even if this one dropped the model or the wire.
    pub(crate) fn dispatch(&self, stream: bool) -> Dispatch<'_> {
        self.dispatch_for(stream, &self.upstream_model)
    }

    /// The same bundle, asking for `upstream_model` instead of the provider's
    /// configured default.
    ///
    /// The router resolves a *target* out of a pool, and a target is a
    /// provider plus the model that provider serves it under. Dispatching on the
    /// configured model alone would send every entry of a three-model pool to
    /// whichever one the config names, so the override is the request's own
    /// model — empty meaning "the caller named none", which falls back to the
    /// configured default so a provider-addressed dispatch still works.
    pub(crate) fn dispatch_for<'a>(
        &'a self,
        stream: bool,
        upstream_model: &'a str,
    ) -> Dispatch<'a> {
        self.dispatch_for_key(stream, upstream_model, self.pick_key())
    }

    /// [`Self::dispatch_for`] for a credential the caller has already chosen,
    /// so the same index that served an attempt can be handed its verdict.
    pub(crate) fn dispatch_for_key<'a>(
        &'a self,
        stream: bool,
        upstream_model: &'a str,
        key: usize,
    ) -> Dispatch<'a> {
        self.dispatch_for_key_with_budget(stream, upstream_model, key, None)
    }

    /// [`Self::dispatch_for_key`] carrying the request's own remaining budget.
    ///
    /// The budget is read here rather than off a provider field because it is
    /// a **request** fact, and one provider row serves many requests. The
    /// deadline is on the canonical, so this is the one place the two meet.
    pub(crate) fn dispatch_for_key_with_budget<'a>(
        &'a self,
        stream: bool,
        upstream_model: &'a str,
        key: usize,
        deadline: Option<ar_route::Deadline>,
    ) -> Dispatch<'a> {
        Dispatch {
            base_url: &self.base_url,
            endpoint: self.endpoint.as_deref(),
            wire_format: self.wire_format,
            api_key: self.api_keys.get(key).map_or("", String::as_str),
            upstream_model,
            stream,
            headers: &self.headers,
            openai_chat_capabilities: Some(&self.openai_chat_capabilities),
            stream_start_timeout: self.stream_start_timeout,
            remaining_budget: self
                .deadline
                .as_ref()
                .and_then(ar_route::Deadline::remaining)
                .or_else(|| deadline.as_ref().and_then(ar_route::Deadline::remaining)),
        }
    }

    /// The credential index the next dispatch should use: the next non-cooling
    /// slot *after the one that served last*, wrapping — the rotation that
    /// spreads load across every account instead of burning the first one
    /// until it throttles. When every slot is cooling, the soonest to recover
    /// serves — a throttle window is seconds and the lockout probe has to
    /// happen somewhere, so a fully throttled set still pays one round trip.
    /// An *auth*-locked set is different: [`Self::all_keys_auth_blocked`] is
    /// what refuses those before the socket is spent (MW4).
    #[must_use]
    pub fn pick_key(&self) -> usize {
        let state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cursor = self
            .key_cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        let usable = |slot: &KeySlot| !slot.blocked_until.is_some_and(|t| t > now);
        let n = state.len();
        if n == 0 {
            return 0;
        }

        // 1. Collect all unblocked key indices.
        let usable_indices: Vec<usize> = (0..n).filter(|&i| usable(&state[i])).collect();

        // 2. If all keys are cooling, pick the one soonest to recover.
        if usable_indices.is_empty() {
            return state
                .iter()
                .enumerate()
                .min_by_key(|(_, slot)| slot.blocked_until.unwrap_or(now))
                .map_or(0, |(idx, _)| idx);
        }

        if usable_indices.len() == 1 {
            cursor.last = Some(usable_indices[0]);
            return usable_indices[0];
        }

        // 3. Among unblocked keys, prioritize those with the minimum in-flight load.
        let min_in_flight = usable_indices
            .iter()
            .map(|&i| state[i].in_flight)
            .min()
            .unwrap_or(0);

        let least_loaded: Vec<usize> = usable_indices
            .iter()
            .copied()
            .filter(|&i| state[i].in_flight == min_in_flight)
            .collect();

        // 4. Spread requests via round-robin among the least-loaded keys.
        let start = cursor.last.map_or(0, |l| (l + 1) % n);
        for off in 0..n {
            let idx = (start + off) % n;
            if least_loaded.contains(&idx) {
                cursor.last = Some(idx);
                return idx;
            }
        }

        let winner = least_loaded[0];
        cursor.last = Some(winner);
        winner
    }

    /// Increments the in-flight concurrency count for `key`.
    pub fn acquire_key(&self, key: usize) {
        let mut state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = state.get_mut(key) {
            slot.in_flight = slot.in_flight.saturating_add(1);
        }
    }

    /// Decrements the in-flight concurrency count for `key`.
    pub fn release_key(&self, key: usize) {
        let mut state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = state.get_mut(key) {
            slot.in_flight = slot.in_flight.saturating_sub(1);
        }
    }

    /// Records time-to-headers latency for `key` into its EWMA tracker.
    pub fn record_key_latency(&self, key: usize, elapsed: std::time::Duration) {
        let mut state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = state.get_mut(key) {
            let millis = elapsed.as_millis() as f64;
            let ewma = match slot.latency_ewma_ms {
                Some(prev) => prev * 0.75 + millis * 0.25,
                None => millis,
            };
            slot.latency_ewma_ms = Some(ewma);
        }
    }

    /// Charges or clears the credential an attempt used, per its verdict.
    ///
    /// A throttle (429), an auth refusal (401/403), a spent allowance (402)
    /// and a capacity refusal (5xx) are the statuses a *credential* can
    /// earn: each moves traffic to the next key, on a ladder sized to the
    /// window the status implies — seconds for a throttle, minutes for
    /// capacity, hours for quota. A request-shaped 4xx convicts the
    /// request and charges nothing here; the router's own cooldown table
    /// and the provider breaker handle the endpoint-level view.
    fn note_key_result(
        &self,
        key: usize,
        status: StatusCode,
        retry_after: Option<std::time::Duration>,
    ) {
        let mut state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        let usable = |slot: &KeySlot| !slot.blocked_until.is_some_and(|t| t > now);
        let is_auth = matches!(status.as_u16(), 401 | 403);
        // Whether any *sibling* is still live before this verdict lands —
        // computed before the mutable borrow, so the transition below reads
        // "this key was the last one standing".
        let sibling_live = state
            .iter()
            .enumerate()
            .any(|(i, slot)| i != key && usable(slot));
        let Some(slot) = state.get_mut(key) else {
            return;
        };
        if status.is_success() {
            slot.auth_strikes = 0;
            slot.throttle_strikes = 0;
            slot.capacity_strikes = 0;
            slot.quota_strikes = 0;
            slot.blocked_until = None;
            return;
        }
        match status.as_u16() {
            429 => {
                slot.throttle_strikes = slot.throttle_strikes.saturating_add(1).min(6);
                let backoff = match retry_after {
                    Some(after) => after.max(KEY_THROTTLE),
                    None => {
                        let multiplier = 1_u32 << slot.throttle_strikes.saturating_sub(1).min(5);
                        (KEY_THROTTLE * multiplier).min(KEY_THROTTLE_CAP)
                    }
                };
                slot.blocked_until = Some(now + backoff);
            }
            401 | 403 => {
                slot.auth_strikes = slot.auth_strikes.saturating_add(1).min(6);
                let lockout = KEY_LOCKOUT_BASE * (1 << slot.auth_strikes);
                slot.blocked_until = Some(now + lockout.min(KEY_LOCKOUT_CAP));
            }
            402 => {
                slot.quota_strikes = slot.quota_strikes.saturating_add(1).min(6);
                let backoff = match retry_after {
                    Some(after) => after.max(KEY_QUOTA),
                    None => {
                        let multiplier = 1_u32 << slot.quota_strikes.saturating_sub(1).min(5);
                        (KEY_QUOTA * multiplier).min(KEY_QUOTA_CAP)
                    }
                };
                slot.blocked_until = Some(now + backoff);
            }
            code if code >= 500 => {
                slot.capacity_strikes = slot.capacity_strikes.saturating_add(1).min(6);
                let backoff = match retry_after {
                    Some(after) => after.max(KEY_CAPACITY),
                    None => {
                        let multiplier = 1_u32 << slot.capacity_strikes.saturating_sub(1).min(5);
                        (KEY_CAPACITY * multiplier).min(KEY_CAPACITY_CAP)
                    }
                };
                slot.blocked_until = Some(now + backoff);
            }
            _ => {}
        }
        // The transition, not the steady state: warn exactly once, when the
        // last live credential blocks. Every subsequent refusal while the set
        // is fully locked is already covered by the one line above — and the
        // operator it is for has the provider name and the status (MW4).
        if is_auth && !sibling_live {
            drop(state);
            tracing::warn!(
                provider = %self.id.as_str(),
                status = status.as_u16(),
                "every credential for this provider is now in auth lockout; \
                 dispatches will be refused without a round trip until a lockout expires"
            );
        }
    }

    /// How many credentials are usable right now — none inside a throttle or
    /// auth lockout. `0` for a keyless row, which is also the answer that
    /// keeps the attempt loop from re-asking a provider with nothing to
    /// rotate to.
    ///
    /// Read-only beside [`Self::pick_key`]: it counts the same `blocked_until`
    /// window the picker honours, so "a sibling exists" and "the picker can
    /// reach it" can never disagree.
    #[must_use]
    pub fn usable_key_count(&self) -> usize {
        let state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        state
            .iter()
            .filter(|slot| !slot.blocked_until.is_some_and(|t| t > now))
            .count()
    }

    /// Whether every credential is in an auth lockout right now (MW4).
    ///
    /// The refusal gate for a fully dead key set: when this holds, a dispatch
    /// can only spend a round trip on an account the credential layer already
    /// knows is refused, so [`HttpExec::post_chat`] errors instead. Throttle
    /// windows (429) do not count — they are seconds long and the lockout
    /// probe must still happen; only auth strikes do. An empty or keyless row
    /// never holds, and neither does a set with one usable sibling, so
    /// rotation while any key answers is untouched.
    #[must_use]
    pub fn all_keys_auth_blocked(&self) -> bool {
        let state = self
            .key_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = std::time::Instant::now();
        !state.is_empty()
            && state
                .iter()
                .all(|slot| slot.auth_strikes > 0 && slot.blocked_until.is_some_and(|t| t > now))
    }
}

/// `reqwest`-backed [`ar_route::ArExec`] over `ar-exec`'s core.
///
/// `dyn`-safe by construction: the whole provider set is one heterogeneous
/// list, which is the one case ch.6 allows `dyn` for. `Clone` so a test double
/// and `ar-cli` can share one table across two servers.
pub struct HttpExec {
    core: Arc<ar_exec::ArExec>,
    providers: Vec<ProviderConfig>,
    by_id: HashMap<ProviderId, ProviderConfig>,
    /// Live OAuth connections, one per provider that authenticates by OAuth.
    ///
    /// `Arc` because a connection *is* the shared state: the per-connection
    /// refresh mutex and the terminal slot are the point of it, so a per-request
    /// copy would be a per-request mutex and no circuit at all.
    oauth: HashMap<ProviderId, Arc<Connection<Connected>>>,
}

/// Strips the response envelope a gateway wraps its answers in, when the
/// provider row says it dials that family.
///
/// Keyed on [`ProviderConfig::oauth_executor`] — the family the provider's
/// *id* spells — rather than a live OAuth connection, because the live
/// cline rows authenticate by API key and never touch the OAuth path. The
/// gateway wraps every answer regardless of the credential's shape.
///
/// A Gemini wire is rendered the same way, to the OpenAI completion it answers
/// (docs/22, D6).
///
/// Non-streaming callers only: the body is small and the server buffers it
/// for accounting anyway, so one drain here replaces two downstream
/// confusions (an empty answer *and* a zero usage row). Streams relay
/// untouched until the envelope's streaming shape is pinned by a probe.
///
/// Non-streaming attempts are drained exactly once, wherever they come
/// from: the attempt loop must read the body to scan it for error-shaped
/// 2xx replies (MW1), and holding the live socket open across that scan
/// would keep a connection for bytes nobody is asking for. Draining here
/// hands both the scan and the relay one buffer, and a streamed attempt
/// never reaches this helper — `post_chat` short-circuits those to the
/// chunk relay.
async fn unwrap_response(
    cfg: &ProviderConfig,
    upstream: ar_exec::ChatStream,
    status: StatusCode,
    retry_after: Option<std::time::Duration>,
    model: &str,
) -> Upstream {
    // Drained exactly once on every arm: a `ChatStream` holds the socket,
    // and dropping it unread would close a connection the relay below
    // still owes the client. Non-streaming replies cross the proxy in one
    // buffer whether or not an envelope was claimed.
    let body = match drain_chat(upstream).await {
        Ok(body) => body,
        Err(reason) => {
            // The router reads a 502 as a failed attempt, so it can fail over
            // and the cache never sees the reply.
            return Upstream::failure(StatusCode::BAD_GATEWAY, Bytes::from(reason), retry_after);
        }
    };
    // A whole reply can carry the same part-array `content` a stream can;
    // the marker check keeps a conforming body from paying a re-encode.
    let body = normalize_completion_body(body);
    let single = |body: Bytes| Upstream {
        status,
        retry_after,
        error_body: Bytes::new(),
        stream: Box::pin(futures::stream::once(async move { body })),
        cut: Default::default(),
    };
    // A Gemini, Bedrock or GitLab reply is the provider's own envelope, which
    // neither the router nor an OpenAI client can read as a completion (docs/22,
    // D6). A text reply is rendered as the OpenAI completion it answers; anything
    // else relays as it arrived. Streams never reach this helper.
    if matches!(
        cfg.wire_format,
        WireFormat::Gemini | WireFormat::Bedrock | WireFormat::Gitlab
    ) {
        let rendered = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| match cfg.wire_format {
                WireFormat::Bedrock => ar_translate::bedrock_response_to_openai(&value, model),
                WireFormat::Gitlab => ar_translate::gitlab_response_to_openai(&value, model),
                _ => ar_translate::gemini_response_to_openai(&value, model),
            })
            .and_then(|value| serde_json::to_vec(&value).ok());
        return match rendered {
            Some(bytes) => single(Bytes::from(bytes)),
            None => single(body),
        };
    }
    if cfg.oauth_executor() != Some(OAuthKind::Cline) {
        return single(body);
    }
    match ar_exec::unwrap_cline(&body) {
        // A `success: false` envelope is a failure wearing a 200 — or, when the
        // *upstream* failed, wearing the gateway's own 500: hand the router a
        // non-2xx verdict with the gateway's own payload, which is what the
        // loop scans for its stop rows and charges for its cooldowns. The
        // status override below converts it back. Cline flattens the upstream's
        // Retry-After into the body rather than a header, so the envelope's own
        // hint is honoured when no header carried one.
        Some(Err(failure_status)) => {
            let hinted = retry_after.or_else(|| ar_exec::cline_retry_after(&body));
            Upstream::failure(failure_status, body, hinted)
        }
        Some(Ok(inner)) => single(normalize_completion_body(inner)),
        // Not an envelope: the gateway answered bare, so relay the exact
        // bytes rather than a re-encode of them.
        None => single(body),
    }
}

impl Clone for HttpExec {
    fn clone(&self) -> Self {
        // `ar_exec::ArExec` is `Clone` (one `reqwest::Client` holding the pool);
        // the provider tables are small and `Copy`-enough to be worth sharing
        // over re-deriving from config. The connections are `Arc`-shared, which
        // is what keeps a clone from losing the single-flight guarantee.
        Self {
            core: Arc::clone(&self.core),
            providers: self.providers.clone(),
            by_id: self.by_id.clone(),
            oauth: self.oauth.clone(),
        }
    }
}

impl HttpExec {
    /// The `ar-exec` core, for a caller that has to render a request without
    /// dispatching it.
    ///
    /// A seam rather than a public surface: rendering a body is a decision the
    /// executor owns, so this exists so a dispatch test can assert the wire
    /// without a socket. A test that needed a live upstream to check the body
    /// would assert nothing about the body.
    #[cfg(test)]
    pub(crate) fn core(&self) -> &ar_exec::ArExec {
        &self.core
    }

    /// Builds an executor over `providers`. The first entry is the default when
    /// a request names no routable candidate.
    ///
    /// OAuth sessions are connected here rather than at config-build time,
    /// because this is where the one `reqwest` client lives: the refresher reuses
    /// [`ar_exec::ArExec::client`] instead of opening a second pool, which
    /// `ar-exec`'s module docs make the rule.
    ///
    /// A session whose access token will not connect is reported on stderr and
    /// left out of the table. It is not an error the server cannot start over —
    /// one dead account should not take a proxy with nine live ones down — and
    /// `ar doctor` is where the operator sees it (stderr, not stdout:
    /// `docs/06`).
    ///
    /// # Errors
    ///
    /// When the `reqwest` client cannot be constructed (TLS backend missing).
    pub fn new(providers: Vec<ProviderConfig>) -> Result<Self, String> {
        let core = ar_exec::ArExec::new().map_err(|e| format!("reqwest client: {e}"))?;
        let by_id = providers
            .iter()
            .cloned()
            .map(|p| (p.id.clone(), p))
            .collect();

        // One pool for the whole process: connections share it because they are
        // keyed by token hash, and two connections sharing a *pool* is fine
        // where two connections sharing a *refresh token* is the bug F-HIGH-4
        // names.
        let pool = Arc::new(RotationPool::new());
        let refresher: Arc<dyn Refresher> = Arc::new(HttpRefresher::new(core.client()));
        let mut oauth = HashMap::new();
        for p in &providers {
            // `let Some(..) else { continue }` rather than a `.filter(..)` plus an
            // `expect`: the filter would make the invariant a runtime check, and
            // AGENTS.md forbids `expect` outside tests.
            let Some(auth) = &p.oauth else { continue };
            // The executor has to match the provider id. A session hand-built for a
            // provider this build has no executor for is refused rather than
            // connected: R1's `kilocode` would otherwise get a guessed carve-out
            // table and a live connection nobody traced.
            if p.oauth_executor() != Some(auth.session.kind()) {
                eprintln!(
                    "ar: oauth session for {} DISABLED — this build has no executor for it; \
                     `ar doctor` reports why",
                    p.id.as_str()
                );
                continue;
            }
            match Connection::pending(
                auth.session.clone(),
                Arc::clone(&pool),
                Arc::clone(&refresher),
            )
            .connect(auth.token())
            {
                Ok(conn) => {
                    oauth.insert(p.id.clone(), Arc::new(conn));
                }
                Err(e) => eprintln!(
                    "ar: oauth session for {} DISABLED — {e}; `ar doctor` reports why",
                    p.id.as_str()
                ),
            }
        }

        Ok(Self {
            core: Arc::new(core),
            providers,
            by_id,
            oauth,
        })
    }

    /// Configured providers, in fallback order.
    #[must_use]
    pub fn providers(&self) -> &[ProviderConfig] {
        &self.providers
    }

    /// Looks one provider up by id.
    #[must_use]
    pub fn provider(&self, id: &ProviderId) -> Option<&ProviderConfig> {
        self.by_id.get(id)
    }

    /// The live OAuth connection for `id`, when it has one.
    ///
    /// `None` for every API-key provider, and for a provider whose session failed
    /// to connect — which is why the connection table is built once at boot
    /// rather than looked up per request.
    #[must_use]
    pub fn oauth(&self, id: &ProviderId) -> Option<&Arc<Connection<Connected>>> {
        self.oauth.get(id)
    }
}

impl std::fmt::Debug for HttpExec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `ProviderConfig` carries credentials, and `Debug` on them would print
        // the secrets. Count the tables instead.
        f.debug_struct("HttpExec")
            .field("providers", &self.providers.len())
            .field("oauth", &self.oauth.len())
            .finish_non_exhaustive()
    }
}

impl ArRouteExec for HttpExec {
    fn post_chat<'a>(
        &'a self,
        provider: &'a ProviderId,
        canonical: &'a CanonicalRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Upstream, ExecError>> + Send + 'a>> {
        Box::pin(async move {
            let cfg = self
                .by_id
                .get(provider)
                .ok_or_else(|| ExecError::Transport(format!("no such provider: {provider}")))?;

            // MW4: a fully auth-locked key set is refused here, before any
            // socket is spent. The loop's transport arm charges this like any
            // other dispatch failure — provider cooldown plus a breaker tick —
            // so the provider leaves rotation without paying round trips for
            // accounts the credential layer already knows are refused, and the
            // lockout ladder's expiry still probes with a real dispatch.
            // OAuth rows never strike `key_state` (they are exempt from
            // `note_key_result`), so the gate cannot refuse a session row.
            if !self.oauth.contains_key(provider) && cfg.all_keys_auth_blocked() {
                return Err(ExecError::Transport(format!(
                    "all {} credentials for {provider} are in auth lockout; \
                     refusing without a round trip",
                    cfg.api_keys.len()
                )));
            }

            // One fresh token per attempt. The tower `TimeoutLayer` already
            // bounds the handler future, and dropping it drops the `reqwest`
            // request — so this token is the belt to that suspenders, not the
            // only thing between a client hang and a hung socket. It is not
            // threaded from the router because `ar_route::ArExec::post_chat`
            // carries no cancellation channel, and adding one is ar-route's
            // signature to change. A client that hangs up is not left waiting:
            // axum drops the handler future, which drops this call and its
            // `reqwest` request. `tests/disconnect.rs` pins that for both shapes.
            let abort = CancellationToken::new();
            // The model the router picked for *this* attempt, not the provider's
            // configured one: a chain entry names its own model, and every
            // attempt that fell back to the config asked for a model the pool
            // never selected.
            let requested = if canonical.model.is_empty() {
                cfg.upstream_model.as_str()
            } else {
                canonical.model.as_ref()
            };
            // The credential this attempt carries, chosen here so the same
            // index can be handed the verdict below: one key per attempt, the
            // next usable one when an earlier key is still cooling.
            let is_oauth = self.oauth.contains_key(provider);
            let key = cfg.pick_key();
            if !is_oauth {
                cfg.acquire_key(key);
            }
            let dispatch_start = std::time::Instant::now();
            // The request's own remaining budget bounds this attempt: the
            // model deadline is enforced around the whole loop, so an attempt
            // allowed to wait longer than it would spend the entire budget on
            // one target and the chain would never reach its fallback.
            let shape = cfg.dispatch_for_key_with_budget(
                canonical.stream,
                requested,
                key,
                canonical.deadline,
            );
            // The provider's wire is rendered by `ar-exec`, not by the caller: the canonical
            // body is a provider-neutral shape, and translating it into the
            // registry's declared dialect is the executor's job. The OpenAI arm is
            // byte-identical to the pre-existing path, so nothing about the default
            // dispatch changes.
            //
            // Rendered here on the API-key branch only. The OAuth branch hands
            // `oauth::Connection::dispatch` the canonical bytes and lets it render,
            // because that function re-posts the same body on a 401 rotation and
            // rendering once outside it would mean either a second render or a body
            // it would render again.
            let stream = match self.oauth.get(provider) {
                Some(conn) => {
                    conn.dispatch(&self.core, &shape, &canonical.body, &abort)
                        .await
                }
                None => {
                    // Rendered here, once, so the API-key path posts a body already
                    // in the provider's wire.
                    let body = match self.core.render_request(&shape, &canonical.body) {
                        // Rendered once, so the API-key path posts a body already in
                        // the provider's wire.
                        Ok(body) => body,
                        // The provider passed `is_dispatchable` at boot, so a wire with
                        // no renderer here means the two drifted — a diagnosable error
                        // rather than a 502-shaped `Upstream`.
                        Err(e) => {
                            if !is_oauth {
                                cfg.release_key(key);
                            }
                            return Err(flatten(e));
                        }
                    };
                    self.core.post_rendered(&shape, body, &abort).await
                }
            };
            let stream = match stream {
                Ok(stream) => stream,
                // R2: a terminal session is a 401 that *names the account*, not a
                // bare 502. The router classifies a 401 as a failover candidate
                // (another chain may still work) and the client gets a body it can
                // branch on.
                Err(ar_exec::ExecError::OAuthTerminal(report)) => {
                    if !is_oauth {
                        cfg.release_key(key);
                    }
                    return Ok(Upstream::failure(
                        StatusCode::UNAUTHORIZED,
                        report.client_body(),
                        None,
                    ));
                }
                Err(e) => {
                    if !is_oauth {
                        cfg.release_key(key);
                    }
                    return Err(flatten(e));
                }
            };

            let status = stream.status();
            ar_route::record_upstream_headers();
            let retry_after = stream.retry_after();
            // The credential layer's own verdict on the key that carried the
            // attempt. OAuth sessions manage their own rotation and never
            // read the `api_keys` list, so they are exempt.
            if !is_oauth {
                cfg.note_key_result(key, status, retry_after);
                if status.is_success() {
                    cfg.record_key_latency(key, dispatch_start.elapsed());
                }
            }
            if !status.is_success() {
                if !is_oauth {
                    cfg.release_key(key);
                }
                let (status, body, _) = stream.into_failure().await;
                // Cline's upstream failures arrive as HTTP 500 wearing the
                // `{success:false}` envelope, so the non-2xx arm never reaches
                // `unwrap_response` — the embedded upstream status (a 429
                // throttle, a 402 spent allowance) and its `retry_after_seconds`
                // hint have to be read here, where the body is already drained.
                let (status, hinted) = if cfg.oauth_executor() == Some(OAuthKind::Cline) {
                    let resolved = ar_exec::cline_failure_status(&body);
                    let hint = retry_after.or_else(|| ar_exec::cline_retry_after(&body));
                    (resolved.unwrap_or(status), hint)
                } else {
                    (status, retry_after)
                };
                return Ok(Upstream::failure(status, body, hinted));
            }

            // A gateway's private envelope comes off before the router ever
            // sees the body, on non-streaming attempts only: draining a stream
            // here would serialize the relay the client is already reading.
            // Non-streaming replies are drained exactly once (the loop's error
            // scan and the accounting buffer share the one chunk); streams
            // keep the raw relay.
            if canonical.stream {
                // A body error ends the stream early. It must not look like a
                // finished reply, so it is recorded in `cut` for the relay.
                let cut = ar_route::CutFlag::default();
                let flag = cut.clone();
                // Bedrock's frames are binary and GitLab answers a whole document, so
                // both are re-spelled as OpenAI SSE here; every other wire relays its
                // bytes untouched.
                let model = canonical.model.as_ref();
                let source: futures::stream::BoxStream<'static, _> = match cfg.wire_format {
                    WireFormat::Bedrock => stream.into_bedrock_sse(model).boxed(),
                    WireFormat::Gitlab => stream.into_gitlab_sse(model).boxed(),
                    _ => stream.into_bytes().boxed(),
                };
                let chunks = source.filter_map(move |chunk| {
                    futures::future::ready(match chunk {
                        Ok(bytes) => Some(bytes),
                        Err(e) => {
                            tracing::warn!(error = ?e, "upstream stream ended early");
                            flag.store(true, std::sync::atomic::Ordering::SeqCst);
                            None
                        }
                    })
                });
                // Part-array `content` becomes the string form every reader
                // downstream assumes, before any of them see a byte.
                let chunks = normalize_content_stream(chunks.boxed());
                let boxed_stream: ar_route::ChunkStream = if is_oauth {
                    chunks
                } else {
                    Box::pin(KeyReleaseStream {
                        inner: chunks,
                        cfg: cfg.clone(),
                        key,
                    })
                };
                return Ok(Upstream {
                    status,
                    // A 2xx can still carry `Retry-After` (an overloaded
                    // stream asking the *client* to slow down), and the router
                    // reports it.
                    retry_after,
                    error_body: Bytes::new(),
                    stream: boxed_stream,
                    cut,
                });
            }
            let unwrapped =
                unwrap_response(cfg, stream, status, retry_after, canonical.model.as_ref()).await;
            if !is_oauth {
                cfg.release_key(key);
            }
            Ok(unwrapped)
        })
    }

    /// POSTs a media body and reads the whole reply.
    ///
    /// The one per-provider rewrite chat gets for free from `render_request`
    /// is done here by hand: a routed media request names a combo or
    /// `provider/model`, and the upstream wants its own spelling. JSON bodies
    /// get the `model` field replaced; multipart bodies cannot be rewritten
    /// without re-encoding them, so they forward verbatim and the caller's form
    /// data must already spell the upstream's model.
    fn post_media<'a>(
        &'a self,
        provider: &'a ProviderId,
        model: Option<&'a str>,
        endpoint: &'a str,
        content_type: &'a str,
        body: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<MediaReply, ExecError>> + Send + 'a>> {
        Box::pin(async move {
            let cfg = self
                .by_id
                .get(provider)
                .ok_or_else(|| ExecError::Transport(format!("no such provider: {provider}")))?;

            // No media executor exists behind an OAuth session in this build,
            // and the failure has to say so: a session that fell through to the
            // API-key branch would send an empty bearer and report the
            // provider's own 401 as if it were a media verdict.
            if self.oauth.contains_key(provider) {
                return Err(ExecError::Transport("oauth sessions do not serve media endpoints in this build; configure an api-key provider for media"
                    .to_owned()));
            }

            let endpoint = ar_exec::MediaEndpoint::from_path(endpoint).ok_or_else(|| {
                ExecError::Transport(format!("unknown media endpoint path: {endpoint}"))
            })?;

            let shape = cfg.dispatch(false);
            // The caller's model wins over the provider's configured one. The
            // media path reaches here the same way the chat path does — a chain
            // entry names a provider *and* a model — and dropping it here is what
            // made `/v1/embeddings` ask every target for the provider's default
            // instead of the one its chain entry named. `None` (a direct
            // provider-keyed request with no chain) keeps the configured model.
            let shape = match model {
                Some(m) => shape.with_upstream_model(m),
                None => shape,
            };
            let bytes = rewrite_json_model(body, content_type, shape.upstream_model);

            let abort = CancellationToken::new();
            let reply = self
                .core
                .post_media(
                    endpoint,
                    &shape,
                    &ar_exec::MediaBody {
                        content_type,
                        bytes: bytes.as_deref().unwrap_or(body),
                    },
                    &abort,
                )
                .await
                .map_err(flatten)?;

            Ok(MediaReply {
                status: reply.status,
                body: reply.bytes,
                content_type: reply.content_type,
                retry_after: reply.retry_after,
            })
        })
    }

    fn usable_credentials(&self, provider: &ProviderId) -> usize {
        // OAuth sessions rotate inside their own connection and never read
        // `api_keys`, so they answer 0: the loop's per-credential re-ask is
        // for API-key pools only. An unknown provider answers 0 too — there
        // is no pool to rotate through.
        if self.oauth.contains_key(provider) {
            return 0;
        }
        self.by_id
            .get(provider)
            .map_or(0, ProviderConfig::usable_key_count)
    }
}

/// Drains a live upstream response into one buffer.
///
/// The single drain for non-streaming attempts: `post_chat` must read the
/// body to strip a gateway envelope, and the attempt loop must read it again
/// to scan for error-shaped 2xx replies — both work off buffers, never off
/// the socket, so a read error here ends the relay rather than retrying it.
async fn drain_chat(upstream: ar_exec::ChatStream) -> Result<Bytes, String> {
    use futures::StreamExt as _;
    let mut buffered = Vec::new();
    // `into_bytes` returns an unnamed generator stream: `Unpin` is not
    // implemented for it, so it is polled under `Box::pin`.
    let mut chunks = Box::pin(upstream.into_bytes());
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Ok(bytes) => {
                if buffered.len() + bytes.len() > NON_STREAM_BODY_BYTES {
                    return Err(format!(
                        "upstream reply exceeds {NON_STREAM_BODY_BYTES} bytes"
                    ));
                }
                buffered.extend_from_slice(&bytes);
            }
            // A cut reply is a failure, not a shorter success. Returning the
            // partial body here answered 200 with truncated JSON, and the
            // cache stored it for its full TTL.
            Err(e) => {
                tracing::warn!(error = ?e, "upstream reply cut before it completed");
                return Err(format!("upstream reply cut before it completed: {e:?}"));
            }
        }
    }
    Ok(Bytes::from(buffered))
}

/// Largest non-streaming reply the gateway will buffer. A chat completion is
/// text; past this the reply is refused as a 502 rather than held in memory.
/// The stream path is not capped here: it relays chunk by chunk.
const NON_STREAM_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Replaces the `model` field of a JSON body with `upstream_model`.
///
/// `None` means "forward as-is": a non-JSON body, an unparseable one, or an
/// empty `upstream_model` (the config spells the upstream name as its own
/// routing id) all forward verbatim. Rewriting a body that failed to parse
/// would mean inventing a wire, and a multipart body re-encoded here would be
/// a shape no provider documents — `AGENTS.md`'s one hard prohibition.
fn rewrite_json_model(body: &[u8], content_type: &str, upstream_model: &str) -> Option<Vec<u8>> {
    if upstream_model.is_empty() || !content_type.starts_with("application/json") {
        return None;
    }
    let mut value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let model = value.get_mut("model")?;
    *model = serde_json::Value::String(upstream_model.to_owned());
    serde_json::to_vec(&value).ok()
}

/// Flattens `ar_exec::ExecError` into the router's typed error.
///
/// The router's taxonomy has two variants, and the split matters: an **abort**
/// is the client hanging up, which is not the provider's fault and must not
/// cool it or tick its breaker, while a **transport** failure is the
/// provider's. `ar-exec` already draws that line with its own `Aborted`
/// variant; flattening it into a string would throw the distinction away, and
/// a burst of cancelled requests would then take a healthy provider out of
/// rotation for every other client.
///
/// The message still carries the typed detail, because "provider wire format
/// custom has no renderer" and "upstream produced no headers within 110s"
/// send an operator to two entirely different places.
fn flatten(e: ar_exec::ExecError) -> ExecError {
    match e {
        ar_exec::ExecError::Aborted => ExecError::Aborted,
        other => ExecError::Transport(other.to_string()),
    }
}

// ── Content-part normalization ──────────────────────────────────────
//
// Some OpenAI-compatible upstreams stream `choices[].delta.content` as an
// ARRAY of typed parts rather than a string — mistral's chat API emits
// `[{"type":"thinking","thinking":[{"type":"text","text":"…"}]},
//   {"type":"text","text":"…"}]` — seen live on `mistral-5-flash`
// 2026-12-20. Every reader downstream of this boundary reads `content` as a
// string: the dialect re-framer drops the array's text outright (a
// Responses-dialect client received a one-character answer for a full
// completion), the sent-text judges see an empty reply and heal over it, and
// an OpenAI client's own SDK cannot concatenate a list. Thinking parts map
// onto `reasoning_content`, the de-facto field the rest of the proxy
// already reads.
//
// The pass is deliberately narrow: only a `data:` line whose payload parses
// AND actually carries an array `content` is re-encoded; every other byte
// crosses untouched, so a conforming stream still relays byte-identically.

/// Longest single SSE line the stream normalizer will hold before passing it
/// through unexamined. A chat delta is hundreds of bytes; a line past this is
/// not one, and buffering it would let an upstream grow proxy memory.
const NORMALIZE_LINE_CAP: usize = 1024 * 1024;

/// Relays `inner`, rewriting part-array `content` fields into OpenAI's
/// string form. See the section comment above for why this sits at the exec
/// boundary rather than in any one reader.
fn normalize_content_stream(
    mut inner: futures::stream::BoxStream<'static, Bytes>,
) -> ar_route::ChunkStream {
    Box::pin(async_stream::stream! {
        // A `data:` payload is one JSON document on one line — embedded
        // newlines are escaped — so line-at-a-time processing is frame-safe.
        let mut pending: Vec<u8> = Vec::new();
        let mut out: Vec<u8> = Vec::new();
        while let Some(chunk) = inner.next().await {
            pending.extend_from_slice(&chunk);
            let mut start = 0;
            for (i, byte) in pending.iter().enumerate() {
                if *byte == b'\n' {
                    out.extend_from_slice(&normalize_sse_line(&pending[start..=i]));
                    start = i + 1;
                }
            }
            pending.drain(..start);
            if !out.is_empty() {
                yield Bytes::from(std::mem::take(&mut out));
            }
            if pending.len() > NORMALIZE_LINE_CAP {
                // Not a chat delta: let it cross unnormalized rather than
                // hold it for a newline that may never come.
                yield Bytes::from(std::mem::take(&mut pending));
            }
        }
        if !pending.is_empty() {
            out.extend_from_slice(&normalize_sse_line(&pending));
            yield Bytes::from(out);
        }
    })
}

/// Rewrites one relayed line when it is a `data:` payload carrying an
/// array-valued `content`. Everything else — comments, `event:` lines,
/// `[DONE]`, non-SSE bodies — is returned borrowed and byte-identical.
fn normalize_sse_line(line: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let borrowed = || std::borrow::Cow::Borrowed(line);
    let Some(rest) = line.strip_prefix(b"data:") else {
        return borrowed();
    };
    // SSE strips exactly one space after the colon; keep the same rule so the
    // payload offset is honest for both `data: {…}` and `data:{…}`.
    let payload = rest.strip_prefix(b" ").unwrap_or(rest);
    if !content_array_marker(payload) {
        return borrowed();
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(payload) else {
        return borrowed();
    };
    let mut changed = false;
    if let Some(choices) = value
        .get_mut("choices")
        .and_then(serde_json::Value::as_array_mut)
    {
        for choice in choices {
            for key in ["delta", "message"] {
                if let Some(container) = choice.get_mut(key) {
                    changed |= normalize_content_container(container);
                }
            }
        }
    }
    if !changed {
        return borrowed();
    }
    let Ok(json) = serde_json::to_vec(&value) else {
        return borrowed();
    };
    // The payload's own line ending is preserved: `\r\n` stays `\r\n`.
    let ending = if line.ends_with(b"\r\n") {
        &b"\r\n"[..]
    } else if line.ends_with(b"\n") {
        &b"\n"[..]
    } else {
        &b""[..]
    };
    let mut rebuilt = Vec::with_capacity(6 + json.len() + ending.len());
    rebuilt.extend_from_slice(b"data: ");
    rebuilt.extend_from_slice(&json);
    rebuilt.extend_from_slice(ending);
    std::borrow::Cow::Owned(rebuilt)
}

/// Whether `bytes` hold a `"content"` key whose value opens an array — the
/// part-list shape this pass exists for. A `"content"` inside a JSON string
/// arrives escaped (`\"content\"`), which cannot produce the quoted key this
/// scans for.
fn content_array_marker(bytes: &[u8]) -> bool {
    const KEY: &[u8] = b"\"content\"";
    let mut at = 0;
    while at + KEY.len() <= bytes.len() {
        let Some(found) = bytes[at..]
            .windows(KEY.len())
            .position(|w| w == KEY)
            .map(|p| p + at)
        else {
            return false;
        };
        let mut i = found + KEY.len();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b':') {
            at = found + 1;
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'[') {
            return true;
        }
        at = found + 1;
    }
    false
}

/// Rewrites one `content` field inside a `delta` or `message` object when it
/// is a part array. Returns whether anything changed.
///
/// Text-bearing parts join into the string `content` OpenAI clients expect;
/// thinking/reasoning parts join into `reasoning_content`, appended to any
/// the upstream already sent. Parts with no text contribute nothing — they
/// had no string form to lose.
fn normalize_content_container(container: &mut serde_json::Value) -> bool {
    let Some(slot) = container.get_mut("content") else {
        return false;
    };
    if !slot.is_array() {
        return false;
    }
    let parts = match std::mem::take(slot) {
        serde_json::Value::Array(parts) => parts,
        other => {
            *slot = other;
            return false;
        }
    };
    let mut text = String::new();
    let mut reasoning = String::new();
    for part in &parts {
        if let Some(s) = part.as_str() {
            text.push_str(s);
            continue;
        }
        match part.get("type").and_then(serde_json::Value::as_str) {
            Some("thinking") | Some("reasoning") | Some("redacted_thinking") => {
                push_part_text(&mut reasoning, part.get("thinking"));
                push_part_text(&mut reasoning, part.get("text"));
            }
            _ => push_part_text(&mut text, part.get("text")),
        }
    }
    *slot = serde_json::Value::String(text);
    if !reasoning.is_empty() {
        match container.get_mut("reasoning_content") {
            Some(serde_json::Value::String(existing)) => existing.push_str(&reasoning),
            _ => {
                container["reasoning_content"] = serde_json::Value::String(reasoning);
            }
        }
    }
    true
}

/// Appends the text a content part carries: a plain string, or a list of
/// sub-parts each holding a `text` field (the shape a `thinking` part uses).
fn push_part_text(out: &mut String, value: Option<&serde_json::Value>) {
    match value {
        Some(serde_json::Value::String(s)) => out.push_str(s),
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                match item {
                    serde_json::Value::String(s) => out.push_str(s),
                    other => push_part_text(out, other.get("text")),
                }
            }
        }
        _ => {}
    }
}

/// The whole-body counterpart of [`normalize_sse_line`], for the non-streaming
/// arm: a buffered completion whose `message.content` is a part array is
/// re-encoded once, here, so every downstream reader keeps its string
/// assumption. Returns the original bytes untouched unless a rewrite happened.
fn normalize_completion_body(body: Bytes) -> Bytes {
    if !content_array_marker(&body) {
        return body;
    }
    let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return body;
    };
    let mut changed = false;
    if let Some(choices) = value
        .get_mut("choices")
        .and_then(serde_json::Value::as_array_mut)
    {
        for choice in choices {
            for key in ["delta", "message"] {
                if let Some(container) = choice.get_mut(key) {
                    changed |= normalize_content_container(container);
                }
            }
        }
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&value).map(Bytes::from).unwrap_or(body)
}

// The executor is shared across tasks; prove it at compile time rather than
// discovering it from a spawn error on the first concurrent request.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<HttpExec>();
    assert_send_sync::<OAuthAuth>();
};

#[cfg(test)]
mod tests {
    use ar_registry::WireFormat;
    // The trait `HttpExec` implements. Aliased as in the parent module, so
    // `post_chat` resolves here without a second name for one type.
    use ar_route::{ArExec as ArRouteExec, CanonicalRequest, ProviderId, QuotaWindow};
    use axum::http::StatusCode;
    use bytes::Bytes;

    use super::{
        Dispatch, HttpExec, KEY_CAPACITY, KEY_QUOTA, OAuthAuth, OAuthKind, ProviderConfig, Session,
    };

    fn cfg(id: &str) -> ProviderConfig {
        ProviderConfig::new(ProviderId::new(id), "https://x/v1", "k")
    }

    #[test]
    fn defaults_to_the_openai_wire() {
        assert_eq!(cfg("p").wire_format, WireFormat::Openai);
    }

    #[test]
    fn default_wire_is_dispatchable() {
        assert!(cfg("p").is_dispatchable());
    }

    /// A provider-specific dialect is not dispatchable: it has no shared shape.
    ///
    /// The regression this guards is still the one worth guarding — silently
    /// POSTing a canonical OpenAI body to a provider whose registry entry says
    /// something else — it just moved. The guard is now the *absence of a
    /// renderer* rather than "not OpenAI", and the named dialects that used to
    /// fail it now dispatch in their own wire.
    #[test]
    fn a_custom_wire_is_not_dispatchable() {
        let p = cfg("p").with_wire_format(WireFormat::Custom);
        assert!(!p.is_dispatchable());
    }

    #[test]
    fn an_anthropic_wire_is_dispatchable() {
        // The unblock: a Claude-dialect provider used to be refused here, so it
        // never entered a candidate list and could not dispatch at all.
        assert!(
            cfg("p")
                .with_wire_format(WireFormat::Anthropic)
                .is_dispatchable()
        );
    }

    #[test]
    fn keeps_rank_price_weight_and_quota_on_the_config() {
        let p = cfg("p")
            .with_price(0.15)
            .with_rank(3)
            .with_weight(2)
            .with_quota(QuotaWindow::new(100, 10, 0));
        assert_eq!(
            (
                p.input_usd_per_mtok,
                p.rank,
                p.weight,
                p.quota.map(|q| q.remaining())
            ),
            (Some(0.15), 3, 2, Some(90))
        );
    }

    #[test]
    fn clamps_a_zero_weight_to_one() {
        assert_eq!(cfg("p").with_weight(0).weight, 1);
    }

    #[test]
    fn trims_trailing_slash_from_base_url() {
        assert_eq!(cfg("p").base_url, "https://x/v1");
    }

    #[test]
    fn carries_provider_headers_into_the_dispatch_bundle() {
        let p = cfg("p").with_headers([("x-api-key".to_owned(), "v".to_owned())].into());
        assert_eq!(
            p.dispatch(false)
                .headers
                .get("x-api-key")
                .map(String::as_str),
            Some("v")
        );
    }

    #[test]
    fn looks_a_provider_up_by_id() {
        let exec = HttpExec::new(vec![cfg("a"), cfg("b")]).expect("executor builds");
        assert_eq!(
            exec.provider(&ProviderId::new("b")).map(|p| p.id.as_str()),
            Some("b")
        );
    }

    #[test]
    fn reports_unknown_provider_as_absent() {
        let exec = HttpExec::new(vec![cfg("a")]).expect("executor builds");
        assert!(exec.provider(&ProviderId::new("nope")).is_none());
    }

    #[test]
    fn clones_without_sharing_a_mutable_table() {
        let exec = HttpExec::new(vec![cfg("a")]).expect("executor builds");
        let copy = exec.clone();
        assert_eq!(copy.providers().len(), exec.providers().len());
    }

    #[test]
    fn debug_renders_no_credential() {
        let exec = HttpExec::new(vec![cfg("a")]).expect("executor builds");
        assert!(!format!("{exec:?}").contains('k'));
    }

    /// An `oauth:` session's resolved credentials. Synthetic tokens only.
    fn auth(kind: OAuthKind, access: &str, refresh: &str, url: Option<&str>) -> OAuthAuth {
        let mut session = Session::new(kind.as_str(), kind);
        if let Some(url) = url {
            session = session.with_token_url(url);
        }
        OAuthAuth::new(session, access, refresh, Some(2_000_000_000))
    }

    #[test]
    fn connects_an_oauth_session_from_resolved_credentials() {
        let exec = HttpExec::new(vec![
            ProviderConfig::new(ProviderId::new("codex"), "https://x/v1", "").with_oauth(auth(
                OAuthKind::Codex,
                "synthetic-access",
                "synthetic-refresh",
                Some("https://a/t"),
            )),
        ])
        .expect("executor builds");
        assert!(
            exec.oauth(&ProviderId::new("codex")).is_some(),
            "a connected session"
        );
    }

    #[test]
    fn omits_an_oauth_session_whose_access_token_is_empty() {
        // One dead account must not take a proxy with nine live ones down, and it
        // must not become an unauthenticated upstream call either.
        let exec = HttpExec::new(vec![
            ProviderConfig::new(ProviderId::new("codex"), "https://x/v1", "").with_oauth(auth(
                OAuthKind::Codex,
                "  ",
                "",
                Some("https://a/t"),
            )),
        ])
        .expect("executor builds");
        assert!(exec.oauth(&ProviderId::new("codex")).is_none());
    }

    #[test]
    fn omits_an_oauth_session_for_a_provider_this_build_cannot_authenticate() {
        // R1: kilocode keeps no connection rather than a guessed one.
        let exec = HttpExec::new(vec![
            ProviderConfig::new(ProviderId::new("kilocode"), "https://x/v1", "").with_oauth(auth(
                OAuthKind::Cline,
                "synthetic-access",
                "",
                Some("https://a/t"),
            )),
        ])
        .expect("executor builds");
        assert!(exec.oauth(&ProviderId::new("kilocode")).is_none());
    }

    #[test]
    fn reports_a_keyless_provider_without_an_executor_as_dispatchable() {
        // The other half of the same flag: a provider the catalog does *not* label
        // `oauth` is unaffected, or every keyless provider would be dropped.
        assert!(
            ProviderConfig::new(ProviderId::new("ollama"), "https://x/v1", "").is_dispatchable()
        );
    }

    #[test]
    fn reports_a_provider_with_a_matching_executor_and_session_as_dispatchable() {
        let p = ProviderConfig::new(ProviderId::new("codex"), "https://x/v1", "")
            .with_needs_oauth_executor(true)
            .with_oauth(auth(
                OAuthKind::Codex,
                "synthetic-access",
                "synthetic-refresh",
                Some("https://a/t"),
            ));
        assert!(p.is_dispatchable());
    }

    #[test]
    fn reports_an_armed_oauth_session_as_dispatchable() {
        let p = ProviderConfig::new(ProviderId::new("codex"), "https://x/v1", "").with_oauth(auth(
            OAuthKind::Codex,
            "synthetic-access",
            "synthetic-refresh",
            Some("https://a/t"),
        ));
        assert!(p.is_dispatchable());
    }

    #[test]
    fn reports_an_oauth_session_with_no_access_token_as_undispatchable() {
        let p = ProviderConfig::new(ProviderId::new("codex"), "https://x/v1", "").with_oauth(auth(
            OAuthKind::Codex,
            "",
            "synthetic-refresh",
            Some("https://a/t"),
        ));
        assert!(
            !p.is_dispatchable(),
            "an empty bearer must not enter the candidate list"
        );
    }

    #[test]
    fn reports_an_oauth_provider_with_no_known_executor_as_undispatchable() {
        // The F-CRIT-1 gate: an `oauthType` provider this build cannot
        // authenticate is not dispatchable, so it never burns an attempt slot.
        let p = ProviderConfig::new(
            ProviderId::new("kimi-coding"),
            "https://x/v1",
            "synthetic-access",
        )
        .with_needs_oauth_executor(true);
        assert!(
            !p.is_dispatchable(),
            "no executor, so no way to authenticate"
        );
    }

    #[test]
    fn reports_an_anonymous_free_tier_as_dispatchable_without_an_executor() {
        // R1's kilocode: catalogued `oauth`, no executor, and — before the free
        // tier — therefore permanently unroutable. The anonymous mechanism is the
        // one that needs no executor, so it is the only one this gate may admit.
        let p = ProviderConfig::new(ProviderId::new("kilocode"), "https://x/v1", "anonymous")
            .with_needs_oauth_executor(true)
            .with_anonymous(true);
        assert!(p.is_dispatchable());
    }

    #[test]
    fn reports_a_custom_wire_on_the_free_tier_as_undispatchable() {
        // The free tier does not buy a second dialect: the wire gate is first for
        // a reason and the anonymous arm deliberately sits below it.
        let p = ProviderConfig::new(ProviderId::new("kilocode"), "https://x/v1", "anonymous")
            .with_wire_format(WireFormat::Custom)
            .with_anonymous(true);
        assert!(!p.is_dispatchable());
    }

    #[test]
    fn reports_a_session_without_a_refresh_path_as_usable_but_not_renewable() {
        let a = auth(OAuthKind::Cline, "synthetic-access", "", None);
        assert!(a.is_usable());
        assert!(
            !a.can_refresh(),
            "a token with no refresh and no endpoint cannot renew"
        );
    }

    #[test]
    fn keeps_the_access_token_out_of_the_oauth_debug_output() {
        let rendered = format!(
            "{:?}",
            auth(
                OAuthKind::Codex,
                "synthetic-access",
                "synthetic-refresh",
                Some("https://a/t")
            )
        );
        assert!(!rendered.contains("synthetic-access"), "{rendered}");
    }

    #[test]
    fn carries_an_expiry_onto_the_token_it_hands_over() {
        let token = auth(
            OAuthKind::Codex,
            "synthetic-access",
            "synthetic-refresh",
            Some("https://a/t"),
        )
        .token();
        assert!(token.can_refresh());
        assert_eq!(token.access().expose(), "synthetic-access");
        assert!(
            !token.is_expiring(0),
            "an expiry in the future is not stale"
        );
    }
    #[test]
    fn hands_over_a_token_with_no_refresh_row_as_unrenewable() {
        let token = auth(OAuthKind::Cline, "synthetic-access", "", None).token();
        assert!(
            !token.can_refresh(),
            "an empty refresh row is no refresh row"
        );
    }

    #[tokio::test]
    async fn carries_the_session_token_on_an_oauth_dispatch() {
        // R2's client-visible half: `ar-server` turns the terminal error into a
        // 401 whose body names the dead account. Asserted here because the
        // conversion lives at the boundary where the typed error becomes an
        // `Upstream`, and nowhere else.
        let exec = HttpExec::new(vec![
            ProviderConfig::new(ProviderId::new("cline"), "https://x/v1", "")
                .with_needs_oauth_executor(true)
                .with_oauth(auth(
                    OAuthKind::Cline,
                    "synthetic-access",
                    "synthetic-refresh",
                    Some("https://a/t"),
                )),
        ])
        .expect("executor builds");
        let conn = exec
            .oauth(&ProviderId::new("cline"))
            .expect("a live connection");
        conn.quarantine(ar_exec::oauth::TerminalReport {
            provider: "cline".to_owned(),
            refresh_status: 400,
            reason: "invalid_grant",
        })
        .await;

        let outcome = exec
            .post_chat(
                &ProviderId::new("cline"),
                &ar_route::CanonicalRequest::new("m", Bytes::from_static(b"{}")),
            )
            .await
            .expect("a verdict, not an error");

        assert_eq!(
            outcome.status,
            StatusCode::UNAUTHORIZED,
            "a terminal session is a 401, not a 502"
        );
        let text = String::from_utf8(outcome.error_body.to_vec()).expect("utf-8 json");
        assert!(text.contains("oauth_terminal"), "{text}");
        assert!(text.contains("cline"), "{text}");
    }

    /// One dispatch test per newly-unblocked provider family, at the seam where
    /// the wire is chosen. Each asserts the *rendered* body reaches the provider
    /// in its own dialect rather than as a renamed OpenAI one — the defect the
    /// old OpenAI-only gate was preventing, with the gate moved to "has a
    /// renderer" instead of "is OpenAI". Rendering needs no socket, so these
    /// assert the wire without a network round-trip and without a mock upstream.
    fn renders_for(dialect: WireFormat, model: &str) -> (String, serde_json::Value) {
        let exec = HttpExec::new(vec![cfg("p").with_wire_format(dialect).with_model(model)])
            .expect("executor builds");
        // The production bundle, not a re-derived one: a test that built its own
        // `Dispatch` would pass even if `ProviderConfig::dispatch` dropped the
        // model or the wire.
        let shape: Dispatch<'_> = exec
            .provider(&ProviderId::new("p"))
            .expect("configured")
            .dispatch(true);
        // The router's canonical body, which is opaque bytes to it and only
        // `ar-exec` parses it. Built from the same JSON a real inbound dialect
        // canonicalises to, so the renderers see the shape they will see in
        // production rather than a hand-rolled subset.
        let body = CanonicalRequest::new(
            "auto",
            Bytes::from_static(
                br#"{"model":"auto","messages":[
                    {"role":"system","content":"be terse"},
                    {"role":"user","content":"hi"}],
                    "max_tokens":64,"stream":true}"#,
            ),
        )
        .with_stream(true);
        let rendered = exec
            .core()
            .render_request(&shape, &body.body)
            .expect("a renderable wire");
        let text = String::from_utf8(rendered.to_vec()).expect("utf-8 body");
        // Read the parsed value rather than a substring of the text:
        // `serde_json::Map` is a `BTreeMap` here, so the serialised key order is
        // alphabetical and a substring assertion would be asserting on that.
        let value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{dialect:?} body is not json: {text}\n{e}"));
        (text, value)
    }

    #[test]
    fn renders_a_claude_family_dispatch_in_the_anthropic_dialect() {
        let (body, value) = renders_for(WireFormat::Anthropic, "claude-sonnet-4-5");
        assert_eq!(value["system"][0]["text"], "be terse", "{body}");
        assert_eq!(value["max_tokens"], 64, "{body}");
    }

    #[test]
    fn renders_a_responses_family_dispatch_in_the_responses_dialect() {
        let (body, value) = renders_for(WireFormat::OpenaiResponses, "gpt-5.4");
        assert_eq!(value["instructions"], "be terse", "{body}");
        assert_eq!(value["max_output_tokens"], 64, "{body}");
    }

    #[test]
    fn renders_a_gemini_family_dispatch_in_the_gemini_dialect() {
        let (body, value) = renders_for(WireFormat::Gemini, "gemini-3-pro");
        assert_eq!(
            value["systemInstruction"]["parts"][0]["text"], "be terse",
            "{body}"
        );
        assert_eq!(value["generationConfig"]["maxOutputTokens"], 64, "{body}");
    }

    #[test]
    fn renders_an_antigravity_family_dispatch_with_the_gemini_body() {
        let (body, value) = renders_for(WireFormat::Antigravity, "gemini-3-pro");
        assert!(value.get("contents").is_some(), "{body}");
    }

    #[test]
    fn renders_a_cursor_family_dispatch_in_the_cursor_dialect() {
        let (body, value) = renders_for(WireFormat::Cursor, "cursor-small");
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
    fn renders_a_clova_family_dispatch_in_the_clova_dialect() {
        let (body, value) = renders_for(WireFormat::Clova, "HCX-005");
        assert_eq!(value["maxTokens"], 64, "{body}");
        assert!(
            value.get("max_tokens").is_none(),
            "the openai spelling is not a clova key: {body}"
        );
    }

    #[test]
    fn renders_a_kiro_family_dispatch_in_the_kiro_dialect() {
        let (body, value) = renders_for(WireFormat::Kiro, "claude-sonnet-4-5");
        assert_eq!(
            value["conversationState"]["currentMessage"]["userInputMessage"]["modelId"],
            "claude-sonnet-4-5",
            "{body}"
        );
    }

    #[test]
    fn admits_every_named_wire_into_the_candidate_list() {
        // The config-time half of the unblock: a provider that can render used to
        // be refused here, so it never entered a candidate list and could not
        // dispatch at all however willing the provider was.
        for dialect in [
            WireFormat::Anthropic,
            WireFormat::OpenaiResponses,
            WireFormat::Gemini,
            WireFormat::Antigravity,
            WireFormat::Cursor,
            WireFormat::Clova,
            WireFormat::Kiro,
        ] {
            assert!(
                cfg("p").with_wire_format(dialect).is_dispatchable(),
                "{dialect:?}"
            );
        }
    }

    #[test]
    fn leaves_an_openai_dispatch_byte_identical() {
        // The default path must not move for a byte.
        let (body, value) = renders_for(WireFormat::Openai, "llama-3.3-70b");
        assert_eq!(value["model"], "llama-3.3-70b", "{body}");
        // The chat-completions system role stays a role rather than being hoisted
        // onto a top-level `system` block the way the claude arm does.
        assert_eq!(value["messages"][0]["role"], "system", "{body}");
        assert!(
            value.get("system").is_none(),
            "a claude body leaked onto the openai wire: {body}"
        );
    }

    #[test]
    fn a_throttled_credential_moves_traffic_to_the_next() {
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["first".to_owned(), "second".to_owned()],
        );
        assert_eq!(p.pick_key(), 0, "the first credential serves first");

        p.note_key_result(0, StatusCode::TOO_MANY_REQUESTS, None);
        assert_eq!(p.pick_key(), 1, "a 429 cools the key, not the provider");

        p.note_key_result(0, StatusCode::OK, None);
        assert_eq!(
            p.pick_key(),
            0,
            "a success clears the credential's throttle"
        );

        p.note_key_result(0, StatusCode::BAD_GATEWAY, None);
        assert_eq!(
            p.pick_key(),
            1,
            "a 5xx capacity strike cools the key so the sibling serves"
        );
        assert_eq!(
            p.usable_key_count(),
            1,
            "the capacity-cooled key leaves the pool the loop re-asks"
        );

        p.note_key_result(1, StatusCode::FORBIDDEN, None);
        assert_eq!(p.pick_key(), 0, "an auth refusal locks the credential out");
    }

    #[test]
    fn usable_key_count_reports_only_unblocked_credentials() {
        // The attempt loop's credential-rollback budget: it must count the
        // same `blocked_until` window `pick_key` honours, or the loop would
        // re-ask a pool the picker cannot reach — or stop early while a
        // sibling still serves.
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["first".to_owned(), "second".to_owned()],
        );
        assert_eq!(p.usable_key_count(), 2, "both credentials start usable");

        p.note_key_result(0, StatusCode::TOO_MANY_REQUESTS, None);
        assert_eq!(p.usable_key_count(), 1, "a throttled key leaves the pool");

        p.note_key_result(1, StatusCode::FORBIDDEN, None);
        assert_eq!(
            p.usable_key_count(),
            0,
            "a fully locked pool reports nothing to rotate to"
        );

        p.note_key_result(0, StatusCode::OK, None);
        assert_eq!(
            p.usable_key_count(),
            1,
            "a success re-admits its credential to the count"
        );
    }

    #[test]
    fn capacity_and_quota_refusals_cool_the_key_on_their_own_ladders() {
        // The credential-rollback set's two newest members: a 5xx cools on
        // the capacity ladder (minutes), a 402 on the quota ladder (hours),
        // and a request-shaped 4xx charges nothing at all.
        let p = ProviderConfig::with_keys(
            ProviderId::new("ladder-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned()],
        );

        p.note_key_result(0, StatusCode::SERVICE_UNAVAILABLE, None);
        let capacity_until = p.key_state.lock().unwrap()[0].blocked_until;
        assert!(
            capacity_until.is_some_and(|t| t > std::time::Instant::now() + KEY_CAPACITY / 2),
            "a 503 must cool the key on the capacity ladder"
        );

        p.note_key_result(1, StatusCode::PAYMENT_REQUIRED, None);
        let quota_until = p.key_state.lock().unwrap()[1].blocked_until;
        assert!(
            quota_until.is_some_and(|t| t > std::time::Instant::now() + KEY_QUOTA / 2),
            "a 402 must cool the key on the quota ladder, far above capacity"
        );

        p.note_key_result(0, StatusCode::UNPROCESSABLE_ENTITY, None);
        let still_capacity = p.key_state.lock().unwrap()[0].blocked_until;
        assert_eq!(
            still_capacity, capacity_until,
            "a request-shaped 4xx must not touch the credential's window"
        );

        p.note_key_result(0, StatusCode::OK, None);
        assert_eq!(
            p.usable_key_count(),
            1,
            "only the quota-cooled key remains out of the pool"
        );
    }

    #[test]
    fn keys_round_robin_across_requests() {
        // "Dynamic round robin of the accounts within each provider": three
        // healthy credentials must serve three consecutive requests in
        // rotation, not three dispatches onto account #1.
        let p = ProviderConfig::with_keys(
            ProviderId::new("three-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        let first = p.pick_key();
        let second = p.pick_key();
        let third = p.pick_key();
        assert_eq!(
            (first, second, third),
            (0, 1, 2),
            "healthy credentials rotate: got {first},{second},{third}"
        );
        assert_eq!(p.pick_key(), 0, "the rotation wraps");
    }

    #[test]
    fn rotation_skips_the_cooling_key_and_resumes_after_it() {
        let p = ProviderConfig::with_keys(
            ProviderId::new("three-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
        );
        // Land the cursor on 1 so the next pick starts at 2.
        assert_eq!(p.pick_key(), 0);
        assert_eq!(p.pick_key(), 1);
        p.note_key_result(2, StatusCode::TOO_MANY_REQUESTS, None);
        assert_eq!(
            p.pick_key(),
            0,
            "a cooling key is skipped without breaking the rotation"
        );
        // The wrapped rotation lands back on the cooled key only when it is
        // usable again — but it must not be stuck: the pick after 0 is 1.
        assert_eq!(p.pick_key(), 1);
    }

    #[test]
    fn a_fully_auth_locked_set_is_refused() {
        // MW4: the opencode-zen shape — every key 403, so the set is dead and
        // a dispatch can only buy a refused round trip.
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned()],
        );
        p.note_key_result(0, StatusCode::FORBIDDEN, None);
        p.note_key_result(1, StatusCode::FORBIDDEN, None);
        assert!(
            p.all_keys_auth_blocked(),
            "every key struck and cooling means refuse"
        );
    }

    #[test]
    fn one_live_sibling_keeps_the_set_dispatchable() {
        // Rotation while any key answers is untouched: the refusal gate must
        // never fire on a partially healthy set.
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned()],
        );
        p.note_key_result(0, StatusCode::FORBIDDEN, None);
        assert!(!p.all_keys_auth_blocked());
    }

    #[test]
    fn a_throttled_set_is_not_auth_locked() {
        // 429 windows are seconds long and the probe still has to happen —
        // only auth strikes may refuse.
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned()],
        );
        p.note_key_result(0, StatusCode::TOO_MANY_REQUESTS, None);
        p.note_key_result(1, StatusCode::TOO_MANY_REQUESTS, None);
        assert!(!p.all_keys_auth_blocked());
    }

    #[test]
    fn an_expired_lockout_is_dispatchable_again() {
        // Backdate the lockouts: the ladder's expiry is the recovery probe,
        // and a set whose windows have passed must answer for itself again.
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["a".to_owned(), "b".to_owned()],
        );
        p.note_key_result(0, StatusCode::UNAUTHORIZED, None);
        p.note_key_result(1, StatusCode::UNAUTHORIZED, None);
        assert!(p.all_keys_auth_blocked());
        {
            let mut state = p
                .key_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in state.iter_mut() {
                slot.blocked_until = Some(std::time::Instant::now());
            }
        }
        assert!(!p.all_keys_auth_blocked());
    }

    #[test]
    fn concurrency_aware_key_selection_picks_idle_sibling_over_busy_key() {
        let p = ProviderConfig::with_keys(
            ProviderId::new("two-keys"),
            "https://x/v1",
            vec!["k0".to_owned(), "k1".to_owned()],
        );
        // Initially, key 0 serves first
        assert_eq!(p.pick_key(), 0);
        // Dispatch starts on key 0:
        p.acquire_key(0);

        // While key 0 is busy in flight, subsequent pick_key must choose idle key 1
        assert_eq!(p.pick_key(), 1, "busy key 0 is skipped for idle key 1");
        assert_eq!(
            p.pick_key(),
            1,
            "subsequent request still prefers idle key 1"
        );

        // Key 0 finishes request:
        p.release_key(0);

        // Now both keys are idle again; round-robin resumes
        assert_eq!(p.pick_key(), 0);
    }

    #[test]
    fn exponential_backoff_on_repeated_throttles() {
        let p = ProviderConfig::with_keys(
            ProviderId::new("throttled"),
            "https://x/v1",
            vec!["k0".to_owned(), "k1".to_owned()],
        );

        // Strike 1 on k0 without retry-after
        p.note_key_result(0, StatusCode::TOO_MANY_REQUESTS, None);
        {
            let state = p.key_state.lock().unwrap();
            assert_eq!(state[0].throttle_strikes, 1);
        }

        // Strike 2 on k0 without retry-after
        p.note_key_result(0, StatusCode::TOO_MANY_REQUESTS, None);
        {
            let state = p.key_state.lock().unwrap();
            assert_eq!(state[0].throttle_strikes, 2);
        }

        // Success on k0 clears strikes
        p.note_key_result(0, StatusCode::OK, None);
        {
            let state = p.key_state.lock().unwrap();
            assert_eq!(state[0].throttle_strikes, 0);
            assert!(state[0].blocked_until.is_none());
        }
    }

    // ── Content-part normalization ──────────────────────────────────
    //
    // The live shape this guards: mistral's chat stream carries the answer
    // inside `delta.content` part arrays, which every downstream reader
    // (re-framer, sent-text judges, client SDKs) reads as a string. Seen
    // 2026-12-20: a Responses-dialect client received "." for a full answer.

    async fn collect_normalized(chunks: &[&[u8]]) -> Vec<u8> {
        use futures::StreamExt as _;
        let owned: Vec<Bytes> = chunks.iter().map(|c| Bytes::copy_from_slice(c)).collect();
        let inner: futures::stream::BoxStream<'static, Bytes> =
            futures::stream::iter(owned).boxed();
        let mut out = Vec::new();
        let mut stream = super::normalize_content_stream(inner);
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk);
        }
        out
    }

    #[tokio::test]
    async fn part_array_content_is_rewritten_to_string_and_thinking_to_reasoning() {
        let frame = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":[",
            "{\"type\":\"thinking\",\"thinking\":[{\"type\":\"text\",\"text\":\"I need respond\"}]},",
            "{\"type\":\"text\",\"text\":\"I have confirmed the details\"}]},",
            "\"finish_reason\":null}]}\n\n"
        );
        let out = collect_normalized(&[frame.as_bytes()]).await;
        let text = String::from_utf8(out).unwrap();

        assert!(
            text.contains("\"content\":\"I have confirmed the details\""),
            "{text}"
        );
        assert!(
            text.contains("\"reasoning_content\":\"I need respond\""),
            "{text}"
        );
        assert!(!text.contains("\"type\":\"thinking\""), "{text}");
    }

    #[tokio::test]
    async fn a_data_line_split_across_chunks_is_still_rewritten() {
        let whole = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"split\"}]}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mid = whole.len() / 2;
        let out = collect_normalized(&[&whole.as_bytes()[..mid], &whole.as_bytes()[mid..]]).await;
        let text = String::from_utf8(out).unwrap();

        assert!(text.contains("\"content\":\"split\""), "{text}");
        assert!(text.contains("data: [DONE]"), "{text}");
    }

    #[tokio::test]
    async fn a_conforming_stream_relayes_byte_identical() {
        let wire = concat!(
            ": keepalive\n\n",
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "event: message\n",
            "data: [DONE]\n\n"
        );
        let out = collect_normalized(&[wire.as_bytes()]).await;

        assert_eq!(
            out,
            wire.as_bytes(),
            "conforming bytes must not be rewritten"
        );
    }

    #[tokio::test]
    async fn crlf_lines_keep_their_ending_when_rewritten() {
        let frame = "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"x\"}]}}]}\r\n";
        let out = collect_normalized(&[frame.as_bytes()]).await;
        let text = String::from_utf8(out).unwrap();

        assert!(text.ends_with("\r\n"), "{text}");
        assert!(text.contains("\"content\":\"x\""), "{text}");
    }

    #[test]
    fn marker_ignores_an_escaped_content_key_inside_a_string() {
        // `\"content\":[` inside answer text is not a content key.
        assert!(!super::content_array_marker(
            br#"{"delta":{"content":"say \"content\":[ loudly"}}"#
        ));
        assert!(super::content_array_marker(
            br#"{"delta":{"content":[{"type":"text"}]}}"#
        ));
        // Whitespace between the tokens still counts.
        assert!(super::content_array_marker(br#"{"content" :  [1]}"#));
    }

    #[test]
    fn whole_body_rewrite_joins_message_content_parts() {
        let body = Bytes::from_static(
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"text","text":"whole "},{"type":"text","text":"answer"}]},"finish_reason":"stop"}]}"#,
        );
        let out = super::normalize_completion_body(body);
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();

        assert_eq!(
            value["choices"][0]["message"]["content"], "whole answer",
            "{value}"
        );
    }

    #[test]
    fn whole_body_without_part_arrays_returns_the_same_bytes() {
        let body = Bytes::from_static(
            br#"{"choices":[{"message":{"role":"assistant","content":"plain"}}]}"#,
        );
        let out = super::normalize_completion_body(body.clone());

        assert_eq!(out, body);
    }
}
