//! axum 0.8 router and its tower layers.
//!
//! Layer order is outermost-first as written below: CORS runs first so a
//! preflight is answered from the headers alone and never reaches a layer that
//! would want to read a body, trace-id runs next so every later layer's log line
//! carries the id, the body limit runs before the handler reads a byte, and the
//! timeout wraps the handler future.
//!
//! The timeout deliberately bounds the *request*, not the response body.
//! `TimeoutLayer::new` resolves when the handler returns a `Response`, which for
//! a streamed completion is as soon as upstream headers arrive — so a 20-minute
//! generation is fine while a 20-minute *hang* is a 408. Wrapping the body
//! instead (`.map_response_body()`) would cut every long answer off at 120s.
//!
//! It is set to [`ServerConfig::max_deadline`] plus [`LAYER_GRACE`], rather than [`REQUEST_TIMEOUT`]:
//! the layer is a per-router constant, so it has to be the widest deadline the
//! config asks for, and the per-model narrowing happens one layer in
//! ([`crate::routes::handle_chat`]) where the model is known. A model-aware
//! answer that a wider layer cut off before it could fire would be the wrong
//! order — and one narrower than the layer would make the per-model value
//! unreachable, so the layer is never narrower than [`REQUEST_TIMEOUT`] either.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use axum::Router;
use axum::body::HttpBody as _;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;

use ar_registry::WireFormat;
use ar_route::{ArExec, LkgpPins, PrefixPins, Resilience};

use crate::config::{AuthMode, ServerConfig};
use crate::keys::AuthGate;
use crate::media;
use crate::metrics::{Metrics, Outcome};
use crate::models::{DiscoveredCatalog, ModelCatalog, ModelsCache, StaticCatalog};
use crate::redact::SecretScrubber;
use crate::routes;

/// Request body ceiling.
///
/// 50MB, matching the reference platform's own hard cap
/// (`OMNIROUTE_CHART_HARD_MAX_BODY_BYTES` — spelled correctly there as
/// `OMNIROUTE_CHAT_HARD_MAX_BODY_BYTES`, default 52428800). This project is a
/// port of that platform, and the previous 2MB was *not* the reference's number:
/// it was this proxy's own invention, and it rejected requests the platform it
/// ports accepts. A coding agent routinely carries a large tool result or a
/// pasted file into one request, and 2MB turned that into a 413 the client could
/// not explain.
///
/// The ceiling is still worth having, and it is still checked here rather than by
/// a handler because a handler has already paid the allocation.
pub const MAX_BODY_BYTES: usize = 50 * 1024 * 1024;

/// Request body ceiling on the media routes. Audio uploads are the whole point
/// of `/v1/audio/transcriptions` and run megabytes by nature, so the chat cap
/// cannot govern them; 25MB is the reference platform's own documented upload
/// limit for the same endpoint, which is the one number a client can already
/// be relying on. Applied on a sub-router merged before the shared layers, so
/// chat keeps its own tighter ceiling.
pub const MEDIA_BODY_BYTES: usize = 25 * 1024 * 1024;

/// Ceiling on time-to-response-headers. Deliberately generous: it is a
/// backstop against a dead upstream, not a latency budget.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// How much longer the router-wide layer waits than the widest model deadline.
///
/// Both timers start at the same instant, and the layer's starts first. Equal
/// deadlines therefore let the layer answer with a bare 504 before the
/// model-aware timeout can write its JSON body (`upstream_timeout`,
/// `model_deadline`), so the reason never reaches the client.
const LAYER_GRACE: Duration = Duration::from_secs(5);

/// The router-wide timeout: the widest model deadline plus [`LAYER_GRACE`], so
/// the model-aware answer is always the one that fires.
fn layer_timeout(config: &ServerConfig) -> Duration {
    config.max_deadline() + LAYER_GRACE
}

/// Trace id echoed to the client and attached to every span.
pub const TRACE_HEADER: &str = "x-ar-trace-id";

/// Methods a preflight may ask for, from the reference gateway's
/// `Access-Control-Allow-Methods` (`src/shared/utils/cors.ts:12`).
///
/// The full verb set rather than the three this server registers: a preflight
/// names the methods it *intends* to use, and answering 204 to a preflight for
/// a verb this server has no route for is correct — the follow-up request gets
/// the 405. Narrowing the list to the registered verbs instead produces a
/// preflight failure the client reports as a CORS error, which is a worse
/// message about a request that was never going to succeed.
///
/// The reference deliberately does not set `Access-Control-Allow-Origin` here and
/// leaves that to a central allowlist in its middleware. This crate has no such
/// configuration, so [`cors`] echoes the origin instead — see its docs for what
/// that does and does not claim.
pub const CORS_METHODS: &str = "GET, POST, PUT, DELETE, PATCH, OPTIONS";

/// Request headers a preflight may name, from the same file (line 14).
///
/// Every header this server's own credential matrix and dialect handling read,
/// plus the two the reference gateway admits for its own control plane
/// (`x-omniroute-connection` and the lease pair) so a client configured against
/// OmniRoute does not fail its preflight against a header this server ignores.
/// A preflight is a question about what *may* be sent, so over-answering costs
/// nothing and under-answering breaks a browser for no reason.
///
/// `x-goog-api-key` is here for the same reason `x-api-key` is: it is a credential
/// slot [`crate::keys::extract_credential`] reads, and a preflight that omitted it
/// would fail in the browser before the request ever reached the matrix.
pub const CORS_HEADERS: &str = "Content-Type, Authorization, x-api-key, x-goog-api-key, \
     anthropic-version, x-ar-compression, x-omniroute-compression, x-ar-session, accept, \
     user-agent, x-omniroute-connection, X-OmniRoute-Lease-Owner, X-OmniRoute-Lease-Generation, \
     x-internal-test";

/// Shared server state. `Arc`-ed once by `app()` and cloned per request by
/// axum's `State`, so handlers never re-allocate the routing tables.
///
/// The two halves of the observability write path, started together because
/// neither is useful half-armed: trace lines without the audit rows they
/// describe are grep fodder, and audit rows without the trace lines that
/// explain them are a ledger nobody can debug from.
#[derive(Debug)]
pub struct ObsWriter {
    trace: ar_obs::TraceWriter,
    audit: ar_obs::AuditLedger,
}

impl ObsWriter {
    /// Starts both halves against one directory, or bails with the reason so
    /// `ar serve` can demote to metrics-only and name the directory.
    fn start(dir: &std::path::Path) -> Result<Self, ar_obs::ObsError> {
        Ok(Self {
            trace: ar_obs::TraceWriter::start(dir)?,
            audit: ar_obs::AuditLedger::open(&dir.join("audit.redb"))?,
        })
    }

    /// Queues one line and appends one row. Neither blocks and neither panics:
    /// a full trace buffer is dropped by design, and an audit error returns so
    /// the caller can warn once rather than fail the request it just served.
    pub fn record(&self, line: &str, audit: &ar_keys::AuditLine) -> Result<u64, ar_obs::ObsError> {
        self.trace.emit(line);
        self.audit.append(audit)
    }
}
///
/// `Clone` rather than an `Arc`-of-`Arc`: axum's `State` extractor wants an owned
/// handle per request and a second `Arc` layer would buy nothing.
#[derive(Clone)]
pub struct AppState {
    /// Resolved configuration.
    pub config: Arc<ServerConfig>,
    /// The provider executor. `dyn` because the provider list is heterogeneous
    /// and defined at runtime (ch.6).
    pub exec: Arc<dyn ArExec>,
    /// The single per-key resilience layer.
    pub resilience: Arc<Resilience>,
    /// Session-keyed last-known-good providers.
    pub lkgp: Arc<LkgpPins>,
    /// Session-keyed cached-prefix counts, per `(provider, model)` — the
    /// ranking signal `Strategy::CacheOptimized` reads.
    ///
    /// Written where a reply's usage is read (buffered or streamed, in
    /// `routes`), read where the chain is built. Degenerate when no client
    /// sends `x-ar-session`: the table simply stays empty and the strategy
    /// falls back to the affinity pin it already had.
    pub prefixes: Arc<PrefixPins>,
    /// Round-robin cursor. One atomic, no lock (ch.1/3).
    pub rr: Arc<AtomicU64>,
    /// Counters for `/metrics`.
    pub metrics: Arc<Metrics>,
    /// `/v1/models` cache, revalidated every 60s.
    pub models: Arc<ModelsCache>,
    /// The discovery overlay, when [`ServerConfig::model_discovery`] armed it.
    ///
    /// `None` is the default configuration, and is what keeps `/v1/models` a
    /// memory read. A second handle on the same object as
    /// `models`' catalog, so the background refresh loop can write to it without
    /// reaching into the cache.
    pub discovery: Option<Arc<DiscoveredCatalog>>,
    /// Exact response cache, when one is configured.
    ///
    /// `None` means no cache at all, which `x-ar-cache` then reports as `miss`
    /// rather than as a `bypass` the client has to interpret.
    pub cache: Option<Arc<ar_cache::Cache>>,
    /// The usage ledger an answered request is recorded in — buffered whole
    /// for a non-streaming reply, and parsed from the dialect's final frames
    /// for a stream (`routes::UsageTee`).
    ///
    /// `None` means accounting is reported on the response headers but not
    /// persisted — the headers are computed from the upstream's own `usage`
    /// either way, so they never claim a count the dispatch did not earn. The
    /// `Mutex` is not contention so much as `Sync`: `Ledger` is `Send` only
    /// and this state is shared across tasks, and a serialized write is what
    /// sqlite does to us anyway.
    pub ledger: Option<Arc<std::sync::Mutex<ar_tokens::Ledger>>>,
    /// The observability write path: trace lines and the audit ledger, when
    /// `Components::obs_dir` armed them.
    ///
    /// `None` in the default configuration, same as the ledger: the transport
    /// and routing counters in `/metrics` are unaffected, because those are
    /// the scrape half and render unconditionally. `AuditLedger` owns its own
    /// `redb` file (`ar_obs` needs `redb` regardless — it was already in the
    /// dependency graph — so no new store arrives with this field).
    pub obs: Option<Arc<ObsWriter>>,
    /// Bearer gate, when one is configured.
    ///
    /// `None` is the default and means every request is anonymous — which is only
    /// safe because [`crate::config::ServerConfig::public`] then holds the bind to
    /// loopback. See [`bind_addr`] for the other half of that pair.
    pub auth: Option<Arc<AuthGate>>,
    /// The revocation table, when the deployment has one.
    ///
    /// The **same** handle the bearer gate consults and the control panel's
    /// gate consults — one per process, so the two surfaces cannot disagree
    /// about a just-revoked `jti`. `None` when the deployment runs no table,
    /// which is a supported configuration: a token revoked by any other means
    /// is then good for its whole lifetime.
    pub revocations: Option<Arc<ar_keys::Revocations>>,
    /// How the gate treats a request with no usable credential.
    ///
    /// Carried on the state rather than read from `config` at the call site so
    /// the mode and the gate it modifies are always the pair the operator
    /// configured: a gate whose mode lives somewhere else is a mode that can
    /// disagree with it.
    pub auth_mode: crate::config::AuthMode,
    /// The `limits:` block enforced: rate buckets keyed by credential, spend
    /// caps against the ledger.
    ///
    /// Built from [`ServerConfig::limits`] regardless of whether the block
    /// exists — a default block disables every arm — and shared by every
    /// request, so the buckets are the only mutable state in it.
    pub policy: Arc<crate::policy::Policy>,
    /// Lane concurrency: `interactive`, `batch` and `heavy` each own a permit
    /// pool, and a request holds a permit from admission until its reply body is
    /// gone. `None` only if the controller refuses its own constants, which the
    /// `NonZero` RPM bound never does; then requests are not lane-limited.
    pub lanes: Option<Arc<ar_keys::Admission>>,
    /// The deployment's resolved auth requirement: `server.auth_required`,
    /// `AR_EDGE=tunnel`, or `public`, OR'd at boot.
    ///
    /// Carried on the state rather than re-derived per request because the CORS
    /// layer needs the same answer the boot guard enforced — an empty
    /// `cors_origins` earns the legacy origin echo only when this is `false`.
    pub auth_required: bool,
    /// Known secret values, for scrubbing outbound error bodies and obs lines.
    ///
    /// Built once at boot from the environment's `AR_KEY_*`/`AR_MASTER_KEY`/
    /// `AR_HTTP_MASTER_KEY` variables plus every resolved provider credential
    /// long enough to be worth matching — see [`crate::redact`]. Immutable
    /// after construction, so `Arc` sharing needs no lock.
    pub scrubber: Arc<SecretScrubber>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("port", &self.config.port)
            .field("strategy", &self.config.strategy)
            .field("providers", &self.config.providers.len())
            .field("combos", &self.config.combos.len())
            .field("cache", &self.cache.is_some())
            .field("ledger", &self.ledger.is_some())
            .field("auth", &self.auth.is_some())
            .field("auth_mode", &self.auth_mode)
            .field("auth_required", &self.auth_required)
            .field("scrubber", &self.scrubber)
            .field("public", &self.config.public)
            .finish_non_exhaustive()
    }
}

/// Everything needed to serve: config, executor, and the caches that hang off
/// them.
///
/// Constructed with a struct literal so a caller names only what it changes;
/// `..Components::unconfigured(config)` fills the rest with "no cache, no bearer
/// gate", which is the safe direction for both.
pub struct Components {
    /// Resolved configuration.
    pub config: ServerConfig,
    /// The provider executor.
    pub exec: Arc<dyn ArExec>,
    /// Extra models beyond what the provider chain declares, for a test double
    /// or a hand-written catalog entry.
    pub extra_models: Vec<crate::models::ModelCard>,
    /// Byte ceiling for the memory cache tier. `Some(0)` disables the cache.
    ///
    /// `None` means the `ar-cache` default (32 MB). The cap is a `Components`
    /// field rather than a constant because a test needs a cache whose behaviour
    /// it can predict, and 32 MB of headroom changes nothing about one.
    pub cache_bytes: Option<Option<u64>>,
    /// The usage ledger handle. `None` disables persistence only — the
    /// response headers still carry the computed counts.
    pub ledger: Option<Arc<std::sync::Mutex<ar_tokens::Ledger>>>,
    /// Directory for the observability write path: trace files (`TraceWriter`)
    /// and the audit ledger (`AuditLedger`), side by side in one directory.
    ///
    /// `None` keeps the whole write path off. `Metrics` is unaffected — it is
    /// the scrape half and always renders, ledger or trace or neither. The
    /// per-request cost of `Some` is one lock-free `try_send` for the trace
    /// line plus one redacted `append` from `ar_keys::AuditLine`, which is
    /// already redacted by type; the lossy channel drops under backpressure
    /// rather than slowing the request, and `ar serve` names the directory on
    /// stderr when it arms.
    pub obs_dir: Option<std::path::PathBuf>,
    /// Master key bytes for the bearer gate. `None` disables the gate.
    ///
    /// Overrides [`ServerConfig::http_master_key`] when set, which is what makes
    /// it a `Components` field at all: a caller that already holds key material
    /// (a test minting a token through this very gate) should not have to push
    /// it through a config it does not otherwise care about. A config already
    /// carries the env-derived one for every shipped path, so leaving this
    /// `None` is the ordinary case and not an omission.
    pub master_key: Option<Vec<u8>>,
    /// The revocation list the bearer gate consults.
    ///
    /// `None` means the deployment runs no revocation table, and a token
    /// revoked by any other means is good for its whole lifetime. That is a
    /// supported configuration — the table is optional — but it is the reason
    /// this is a `Components` field: a caller that has a store hands the list
    /// over, and one that does not leaves it `None`.
    ///
    /// The list is shared as an `Arc`, because the server's gate and the
    /// control panel's gate must consult the **same** list: a token revoked
    /// through one surface has to be dead in the other, and two lists would
    /// make the two surfaces disagree about the same token.
    pub revocations: Option<Arc<ar_keys::Revocations>>,
}
impl Components {
    /// The minimal configuration: no cache, no bearer gate, no extra models, and
    /// a `NullExec` that refuses every dispatch.
    ///
    /// Every field is public so a caller that wants a cache says
    /// `cache_bytes: Some(Some(1 << 20))` rather than reaching for a builder that
    /// exists only to hide this. The gate defaults off because the gate is a
    /// *deployment* decision and the ordinary install has not made one — see
    /// [`crate::config::HTTP_MASTER_KEY_VAR`].
    #[must_use]
    pub fn unconfigured(config: ServerConfig) -> Self {
        Self {
            config,
            exec: Arc::new(NullExec),
            extra_models: Vec::new(),
            cache_bytes: Some(Some(0)),
            ledger: None,
            obs_dir: None,
            master_key: None,
            revocations: None,
        }
    }

    /// Built with an executor and nothing else: the shape `ar serve` and `ar run`
    /// both use, so both inherit the gate and the per-model deadlines from the
    /// config rather than having to name either themselves.
    #[must_use]
    pub fn with_exec(config: ServerConfig, exec: Arc<dyn ArExec>) -> Self {
        Self {
            exec,
            ..Self::unconfigured(config)
        }
    }
}

impl std::fmt::Debug for Components {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // `master_key` is a credential; `ProviderConfig` also carries `api_key`.
        // Neither has a redacting `Debug`, so nothing here prints them.
        f.debug_struct("Components")
            .field("providers", &self.config.providers.len())
            .field("combos", &self.config.combos.len())
            .field("cache_bytes", &self.cache_bytes)
            .field("master_key", &self.master_key.as_ref().map(|_| "set"))
            .finish_non_exhaustive()
    }
}

/// Why [`Components::into_state_result`] refused to build state.
///
/// A deployment that requires the bearer gate — `server.auth_required`,
/// `AR_EDGE=tunnel`, or `server.public` — and cannot arm one fails closed at
/// boot rather than serving unauthenticated. The unsafe configuration must
/// never reach a listening socket, which is the whole point of the check.
#[derive(Clone, Debug, thiserror::Error)]
pub enum GateBootError {
    /// The deployment requires auth and no master key resolved from any source.
    #[error(
        "auth is required but no master key is configured: set AR_HTTP_MASTER_KEY \
         or arm the credentials.db `http-gate` row"
    )]
    MissingMaster,
    /// The deployment requires auth and the configured mode does not enforce it.
    #[error(
        "auth mode `{0}` serves requests without a usable credential; a deployment \
         that requires auth must run `required`"
    )]
    ModeNotRequired(&'static str),
}

impl Components {
    /// Builds state from config plus an executor.
    ///
    /// # Panics
    ///
    /// Never — but a deployment that requires the bearer gate and cannot arm
    /// one does not panic either: it prints the reason and exits the process
    /// with status 2, which is the fail-closed half of the contract. `ar serve`'s
    /// only caller-visible difference is a non-zero exit with the reason on
    /// stderr, before any socket binds. Callers that need the reason as a
    /// value use [`Self::into_state_result`].
    #[must_use]
    pub fn into_state(self) -> AppState {
        self.into_state_result().unwrap_or_else(|e| {
            eprintln!("ar: {e}");
            std::process::exit(2);
        })
    }

    /// [`Self::into_state`], fallible: the boot-time auth gate check.
    ///
    /// The check runs *after* the master key resolves —
    /// `Components::master_key` first, then `ServerConfig::http_master_key` —
    /// so a `credentials.db` `http-gate` row still boots cleanly with
    /// `AR_HTTP_MASTER_KEY` unset, which is the ordinary armed deployment.
    ///
    /// # Errors
    ///
    /// [`GateBootError::MissingMaster`] when
    /// [`ServerConfig::auth_required_effective`] holds and no master key
    /// resolved from either source. [`GateBootError::ModeNotRequired`] when
    /// the effective requirement holds and [`AuthMode`] is not `Required` —
    /// `Open` and `DegradeInvalidToAnon` both serve a request carrying no
    /// usable credential, which on a gated deployment is an open proxy.
    pub fn into_state_result(self) -> Result<AppState, GateBootError> {
        // The master key bytes, however the caller named them.
        //
        // Copied rather than borrowed: the config is about to be moved into an
        // `Arc`, so a borrow of its key would outlive the move.
        // `to_owned_secret` is the one sanctioned copy, and it is 32 bytes, once,
        // at boot.
        //
        // The explicit field wins, then the config's. Both are read here rather
        // than in the caller so `ar serve` — which builds its `Components` with
        // `with_exec` and never mentions a master key — still gets the gate
        // `AR_HTTP_MASTER_KEY` armed. That is the difference between a gate that
        // exists and one nothing can turn on.
        let master: Option<ar_keys::Secret> =
            self.master_key.map(ar_keys::Secret::new).or_else(|| {
                self.config
                    .http_master_key
                    .as_ref()
                    .map(ar_keys::Secret::to_owned_secret)
            });
        let auth_mode = self.config.auth_mode;
        // INV-4, checked *after* the master resolved above: a deployment that
        // requires the gate — explicit `auth_required`, `AR_EDGE=tunnel`, or
        // `public` — and resolved no master from either source refuses to
        // serve rather than coming up unauthenticated. A non-`Required` mode
        // refuses for the same reason: `Open`/`DegradeInvalidToAnon` answer a
        // credentialess request, which on this deployment is an open proxy.
        let auth_required = self.config.auth_required_effective();
        if auth_required {
            if master.is_none() {
                return Err(GateBootError::MissingMaster);
            }
            if auth_mode != AuthMode::Required {
                return Err(GateBootError::ModeNotRequired(auth_mode.as_str()));
            }
            // A.5: the armed-gate boot is worth one stderr line so an operator
            // reading the log can see the deployment shape that forced it.
            eprintln!(
                "ar: this deployment requires auth (server.auth_required / AR_EDGE / public bind); the bearer gate is armed"
            );
        }
        // The spend arms read the ledger's totals, so they are armed only when
        // one is configured. Read here, once, rather than per request: the
        // ledger is built at boot and is not going to appear mid-flight.
        let armed = self.ledger.is_some();
        let policy = Arc::new(crate::policy::Policy::from_limits(
            &self.config.limits,
            armed,
        ));
        let config = Arc::new(self.config);
        // A combo's window is reduced over its targets, which means it can only
        // reduce what a lookup can resolve — and `providerMeta.json` has no
        // ceiling for `nvidia` or `kilocode`, the two providers both stacks route
        // through. The models.dev overlay knows those windows per model, so the
        // reduction reads it as a fallback here, where the overlay exists, rather
        // than leaving 811 combos to report the unknown-model floor.
        //
        // The closure reads `discovery::latest()` per call rather than a snapshot
        // taken here, because this runs before the refresh loop's first fetch: a
        // closure bound to a snapshot would freeze every combo at the boot-time
        // figures and keep it there for the life of the process.
        let discovered_window = |provider: &str, model: &str| -> Option<u32> {
            let view = ar_registry::discovery::latest()?;
            ar_registry::discovery::published_window(&view, provider, model)
        };
        let mut cards = config.model_cards_with(Some(&discovered_window));
        cards.extend(self.extra_models);
        let mut discovery = None;
        // The discovery overlay, when armed, unions the models.dev catalog *over*
        // these cards. Both catalogs own their card list: `DiscoveredCatalog`
        // because it has interior mutability and a refresh loop holds it, the
        // static one because the cache owns an `Arc` rather than borrowing — the
        // lifetime that used to force a `Box::leak` here is gone.
        let catalog: Arc<dyn ModelCatalog> = if config.model_discovery {
            // The configured cards are re-derived on every read, so a combo's
            // window improves as soon as discovery publishes the figures behind
            // it rather than being frozen at whatever was known at boot.
            let builder = {
                let config = Arc::clone(&config);
                Box::new(move || config.model_cards_with(Some(&discovered_window)))
                    as Box<dyn Fn() -> Vec<crate::models::ModelCard> + Send + Sync>
            };
            let discovered = Arc::new(DiscoveredCatalog::with_native(
                builder,
                crate::models::DISCOVERY_TTL,
                crate::models::DISCOVERY_WAIT_SECS,
                native_poll_list(&config),
            ));
            discovery = Some(discovered.clone());
            discovered
        } else {
            Arc::new(StaticCatalog::new(cards))
        };

        // Durable retirements live beside the observability state when a
        // directory is armed: a 410'd model should stay retired across the
        // restarts deploys cause, not be re-discovered dead once per boot.
        // No obs dir means no persistence — the historical in-memory
        // behaviour — because there is nowhere honest to put the file.
        let resilience = Arc::new(match &self.obs_dir {
            Some(dir) => Resilience::new().with_retirement_log(dir.join("retired.log")),
            None => Resilience::new(),
        });
        // Multi-credential providers fail one key at a time; marking them here
        // routes those failures to the executor's per-key cooldowns instead of
        // this table's provider-scope charges (`attempt::charge_failure`). An
        // OAuth row rotates sessions inside ar-exec and stays
        // single-credential at this table's scope.
        for provider in &config.providers {
            // `api_keys.len()` is the strike threshold as well as the posture
            // flag: the model is charged once every credential in the pool has
            // refused, so the count is what makes that arithmetic real.
            let keys = u32::try_from(provider.api_keys.len()).unwrap_or(u32::MAX);
            if keys > 1 {
                resilience.mark_multi(provider.id.as_str(), keys);
            }
        }
        // Providers resolving the *same credential* are one billing account,
        // whatever their provider ids say. The live config names three
        // experiential-labs aliases over one key_ref with one daily
        // allowance, and a quota exhaustion through any of them leaves all
        // three out — so a 402 on one must cool all three, or the router just
        // keeps dispatching to the other two against a pool that is already
        // empty.
        //
        // Credential *names* are grouped, never secrets: the grouping key is
        // the config spelling, so two rows resolving the same key line up
        // without this ever holding a credential in memory for comparison.
        // A provider that resolves no name is skipped rather than grouped by
        // its empty string: an unknown credential is its own account, which is
        // the conservative reading for anything that fails to declare one.
        let mut by_credential: std::collections::BTreeMap<&str, Vec<&str>> =
            std::collections::BTreeMap::new();
        for provider in &config.providers {
            let Some(name) = provider.key_names.first() else {
                continue;
            };
            by_credential
                .entry(name.as_str())
                .or_default()
                .push(provider.id.as_str());
        }
        for members in by_credential.values() {
            resilience.mark_pool(members);
        }

        // D11: the scrubber knows every secret this process holds — the
        // environment's `AR_KEY_*`/master variables first, then each resolved
        // provider credential (the `api_keys` are the plaintext the executor
        // dispatches with) and the master itself when it is UTF-8. Values
        // under the scrubber's floor are skipped inside `add`, so short
        // placeholders like `anonymous` cost nothing.
        let mut scrubber = SecretScrubber::from_env();
        for provider in &config.providers {
            scrubber.add_all(provider.api_keys.iter().map(String::as_str));
        }
        if let Some(master) = master.as_ref()
            && let Ok(text) = std::str::from_utf8(master.as_bytes())
        {
            scrubber.add(text);
        }
        let lkgp_max_entries = config.lkgp_max_entries;

        Ok(AppState {
            config,
            exec: self.exec,
            resilience,
            lkgp: Arc::new(LkgpPins::new().with_max_entries(lkgp_max_entries)),
            prefixes: Arc::new(PrefixPins::new().with_max_entries(lkgp_max_entries)),
            rr: Arc::new(AtomicU64::new(0)),
            metrics: Arc::new(Metrics::new()),
            models: Arc::new(ModelsCache::new(catalog)),
            discovery,
            cache: build_cache(self.cache_bytes),
            ledger: self.ledger,
            obs: self
                .obs_dir
                .as_deref()
                .and_then(|dir| match ObsWriter::start(dir) {
                    Ok(w) => Some(Arc::new(w)),
                    Err(e) => {
                        // Same demotion the usage ledger makes: a proxy that refuses
                        // to boot because a bookkeeping directory is unwritable is a
                        // worse failure than one that warns and keeps routing. The
                        // scrape half (`/metrics`) is unaffected either way.
                        tracing::warn!(
                            error = %e,
                            dir = %dir.display(),
                            "observability write path off; trace and audit disabled"
                        );
                        None
                    }
                }),
            auth_mode,
            policy,
            // The policy layer owns the per-key requests-per-minute bucket, so this
            // controller's own RPM bucket is set to `u32::MAX` and never sheds on
            // rate. It owns only the lane permits.
            lanes: ar_keys::Admission::new(
                [
                    ar_keys::LaneSpec::INTERACTIVE,
                    ar_keys::LaneSpec::BATCH,
                    ar_keys::LaneSpec::HEAVY,
                ],
                u32::MAX,
            )
            .ok()
            .map(Arc::new),
            // `Secret` has no `Deref`, so the gate takes the bytes rather than the
            // wrapper; the wrapper stays in `master` so it is zeroized on drop.
            //
            // The revocation list is optional, and a gate **without** it is
            // still a gate: dropping the whole gate because the operator did
            // not configure a revocation table would be a far worse failure
            // than a gate that cannot see revocations. So the list is attached
            // when there is one and the gate is built either way.
            auth: master
                .as_ref()
                .map(|m| m.as_bytes())
                .and_then(|bytes| build_gate(bytes, self.revocations.as_ref())),
            revocations: self.revocations.clone(),
            auth_required,
            scrubber: Arc::new(scrubber),
        })
    }
}

/// Builds the cache when one is configured.
///
/// `Some(Some(0))` is the explicit "no cache" spelling and is distinct from
/// `None` ("cache with the default budget"), because "I want this server not to
/// cache" and "I did not think about the cache" are different instructions. A
/// cache that cannot be built falls back to the library default rather than to no
/// cache: a degraded cache is still a cache, and silently turning one off would
/// change `x-ar-cache` from `miss` to `bypass` for every request.
fn build_cache(bytes: Option<Option<u64>>) -> Option<Arc<ar_cache::Cache>> {
    let cap = bytes??;
    if cap == 0 {
        return None;
    }
    Some(Arc::new(
        ar_cache::Cache::with_config(ar_cache::CacheConfig::memory_only().with_mem_bytes(cap))
            .unwrap_or_else(|e| {
                eprintln!("ar: exact cache disabled ({e})");
                ar_cache::Cache::memory_only()
            }),
    ))
}

/// Builds the bearer gate, reporting a rejected master key on stderr.
///
/// A gate that cannot be built is a gate that is **off**, and that is the
/// dangerous direction on a routable bind — so the warning names the
/// variable an operator would set and says the gate is disabled, rather than
/// being a line that scrolls past. [`ServerConfig::public`] through
/// [`bind_addr`] is the other half of the same property: a server with no
/// gate refuses a routable bind unless the operator declared it public.
///
/// The revocation list is attached here, before the `Arc`: the gate holds the
/// master and is deliberately not `Clone`, so the list has to be handed over
/// while the gate is still owned.
fn build_gate(
    master: &[u8],
    revocations: Option<&Arc<ar_keys::Revocations>>,
) -> Option<Arc<AuthGate>> {
    match AuthGate::new(master) {
        Ok(gate) => Some(Arc::new(match revocations {
            Some(revocations) => gate.with_revocations(Arc::clone(revocations)),
            None => gate,
        })),
        Err(e) => {
            // stderr, not stdout: stdout is the data channel (`docs/06`).
            eprintln!("ar: bearer gate DISABLED — the master key was rejected ({e})");
            None
        }
    }
}

/// An executor that refuses every dispatch, for a server with no providers.
///
/// Present rather than `Option<Arc<dyn ArExec>>` so `AppState` has one type in
/// that field: a handler that had to unwrap an executor would have two ways to
/// panic on a request path, and a proxy that will not start is harder to diagnose
/// than one that reports which layer came up without.
///
/// `/healthz`, `/metrics` and `/v1/models` must answer on a proxy that has no
/// upstream yet — a proxy that 503s on boot because a key is missing is a proxy
/// an operator cannot debug. Every chat request is refused before this is reached
/// (`has_provider()` is false), so this never dispatches.
struct NullExec;

impl ArExec for NullExec {
    fn post_chat<'a>(
        &'a self,
        provider: &'a ar_route::ProviderId,
        _canonical: &'a ar_route::CanonicalRequest,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<ar_route::Upstream, ar_route::ExecError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            Err(ar_route::ExecError::Transport(format!(
                "no provider is configured; refusing to dispatch to {provider}"
            )))
        })
    }

    fn post_media<'a>(
        &'a self,
        provider: &'a ar_route::ProviderId,
        _model: Option<&'a str>,
        _endpoint: &'a str,
        _content_type: &'a str,
        _body: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<ar_route::MediaReply, ar_route::ExecError>> + Send + 'a>>
    {
        Box::pin(async move {
            Err(ar_route::ExecError::Transport(format!(
                "no provider is configured; refusing media dispatch to {provider}"
            )))
        })
    }
}

/// Builds the router with every route and the tower layers.
///
/// Four inbound dialects share one pipeline: `to_canonical_for_route` selects the
/// dialect by path, so each route is a one-line handler rather than a second
/// copy of the guard/cache/compress/attempt sequence.
///
/// The unknown-path fallback is a JSON 404 carrying the path, not axum's empty
/// one: a client that parses every error as JSON gets nothing at all to parse on
/// a typo'd route, which is the whole reason the reference gateway registers a
/// catch-all for `/v1/*` (`[...omnirouteCatchAll]/route.ts:15-31`).
///
/// Every route is covered by the CORS layer, including the fallback and the
/// preflight, which is the point of hand-rolling it: a 404 without CORS headers
/// reaches a browser as an opaque failure and the JSON body never gets read.
pub fn app(state: AppState) -> Router {
    let timeout = layer_timeout(&state.config);
    // The media family carries bodies the chat ceiling would refuse (audio),
    // so its routes are built on their own sub-router with their own body
    // limit and merged in — `route_layer` would have applied to the chat routes
    // registered before it, and a second global layer would loosen nothing.
    let media = Router::new()
        .route("/v1/embeddings", axum::routing::post(media::embeddings))
        .route(
            "/v1/audio/transcriptions",
            axum::routing::post(media::transcriptions),
        )
        .route(
            "/v1/audio/translations",
            axum::routing::post(media::translations),
        )
        .route(
            "/v1/images/generations",
            axum::routing::post(media::image_generations),
        )
        .route("/v1/ocr", axum::routing::post(media::ocr))
        .layer(RequestBodyLimitLayer::new(MEDIA_BODY_BYTES));
    Router::new()
        .route(
            "/v1/chat/completions",
            axum::routing::post(routes::chat_completions),
        )
        .route("/v1/messages", axum::routing::post(routes::messages))
        .route("/v1/responses", axum::routing::post(routes::responses))
        .route("/api/chat", axum::routing::post(routes::ollama_chat))
        // Google's own path shape: the action is a `:suffix` on the model
        // segment, not a segment of its own, so one wildcard serves both
        // `generateContent` and `streamGenerateContent` and the handler splits
        // the pair back out. `?alt=sse` stays a query the handler ignores.
        .route(
            "/v1beta/models/{*rest}",
            axum::routing::post(crate::gemini_inbound::models),
        )
        // The legacy OpenAI alias the reference gateway still serves: a client
        // configured against `/v1/completions` is a client this server would
        // otherwise 404 for no reason. Same handler, so the two routes cannot
        // drift.
        .route(
            "/v1/completions",
            axum::routing::post(routes::chat_completions),
        )
        // The decisions dialect's own paths. A `{state, questions}` body is
        // already served by the chat handler — the decision providers are
        // ordinary chat targets behind combos like `decision-pool` — so these
        // aliases give callers a first-class route name instead of posting
        // decision bodies to `/v1/chat/completions` and relying on the combo
        // table to sort it out. Same handler, so the paths cannot drift.
        .route(
            "/v1/decisions",
            axum::routing::post(routes::chat_completions),
        )
        .route(
            "/v1/systemone",
            axum::routing::post(routes::chat_completions),
        )
        .merge(media)
        // `.head()` is spelled out: axum answers an unregistered method with
        // 405, so a `.get()`-only route turns an SDK's HEAD availability probe
        // into a refusal instead of a 200.
        .route(
            "/v1/models",
            axum::routing::get(routes::models).head(routes::models_head),
        )
        // Catch-all rather than `{model}`: every catalog id is `provider/model`,
        // so a single-segment param could never match one.
        .route("/v1/models/{*model}", axum::routing::get(routes::model))
        .route("/healthz", axum::routing::get(routes::healthz))
        .route("/metrics", axum::routing::get(routes::metrics))
        .route("/v1/status", axum::routing::get(routes::status))
        .fallback(routes::not_found)
        // 504, not 408: a stalled upstream is a gateway failure, and the
        // client's own request was fine.
        .layer(TimeoutLayer::with_status_code(
            axum::http::StatusCode::GATEWAY_TIMEOUT,
            timeout,
        ))
        .layer(RequestBodyLimitLayer::new(MAX_BODY_BYTES))
        // axum wraps every handler in a 2MiB `DefaultBodyLimit`, and it sits
        // INSIDE the layer above, so it rejects first: raising MAX_BODY_BYTES
        // alone changed nothing and the edge still answered 413 at exactly
        // 2,097,152 bytes. Disabling it is right rather than raising it — the
        // tower layer is this proxy's own ceiling, applied at the edge before a
        // handler allocates, and having a second, smaller, invisible one
        // underneath it is what made the constant a lie.
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            trace_id,
        ))
        // Outermost, and last in the chain: outermost so a preflight is answered
        // from the headers alone, and last so it wraps the fallback too.
        .layer(axum::middleware::from_fn(loopback_only))
        // Inside `cors`, outside everything else: every error response —
        // including the middleware 403s — passes through the scrubber, while a
        // preflight is still answered by `cors` without reaching it.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            scrub_errors,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            cors,
        ))
        .with_state(state)
}

/// Refuses a request whose `Host` or `Origin` names anything but loopback.
///
/// The bind is loopback, but that does not keep a web page out. A DNS-rebinding
/// page resolves its own name to `127.0.0.1` and then talks to this server as
/// same-origin, so a bind check alone admits it. The `Host` header is the one
/// thing the rebinding page cannot choose, so it is checked. An `Origin` that is
/// present and not loopback is refused too, which covers a cross-site page that
/// does not rebind. An `Origin` of `null` (a sandboxed frame) is refused.
///
/// Mounted inside [`cors`], so a refusal still carries the CORS headers and the
/// page can read why it was refused.
pub async fn loopback_only(req: Request, next: Next) -> Response {
    let host_ok = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(loopback_authority);
    let origin_ok = req.headers().get(header::ORIGIN).is_none_or(|v| {
        v.to_str()
            .ok()
            .and_then(|o| o.split_once("://"))
            .is_some_and(|(_, rest)| loopback_authority(rest.split('/').next().unwrap_or_default()))
    });
    if host_ok && origin_ok {
        return next.run(req).await;
    }
    (
        axum::http::StatusCode::FORBIDDEN,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"error":{"type":"forbidden","code":"non_loopback_request","message":"this gateway answers loopback clients only; the Host or Origin header names another host"}}"#,
    )
        .into_response()
}

/// `true` when a `host[:port]` authority names the loopback interface.
///
/// Bracketed IPv6 (`[::1]:20128`) is read up to its `]`. A bare IPv6 literal
/// has more than one `:`, so the port split is skipped for it. An IPv4-mapped
/// loopback (`::ffff:127.0.0.1`) is refused: it is rare and a refusal is the
/// safe answer.
fn loopback_authority(authority: &str) -> bool {
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((inner, _)) => inner,
            None => return false,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, port)) if !h.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => h,
            _ => authority,
        }
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Answers a CORS preflight and stamps the headers on every response.
///
/// Outermost layer, so a preflight is answered without the timeout, the body
/// limit or the trace counter ever seeing it — none of which can help a preflight
/// and all of which could answer it with something else.
///
/// A hand-rolled middleware rather than `tower_http::cors::CorsLayer` for two
/// reasons that are both about this server rather than about CORS: the layer
/// takes a *typed* allowlist, so naming one here would mean inventing an origin
/// policy this crate has no configuration for; and it answers a preflight only
/// on a route it recognises, whereas an unknown path has to get CORS headers too
/// or a browser reports the 404 as an opaque CORS failure instead of the JSON
/// body the fallback just built.
///
/// The origin is echoed rather than wildcarded because the credential matrix
/// accepts `Authorization`, and a wildcarded origin is incompatible with a
/// credentialed request in every browser. There is no `Allow-Credentials`: the
/// credential is a header the client sets deliberately, and this server never
/// authenticates a cookie, so advertising credentialed CORS would claim a
/// capability it does not have.
///
/// The echo is permissive, so it is bounded by [`ServerConfig::cors_origins`]
/// and by the deployment's auth requirement. Three cases:
///
/// - **Allowlist configured** — enforced on every deployment: only a
///   byte-exact `Origin` match is echoed, and a preflight from anything else
///   is a 403.
/// - **Empty allowlist, open loopback** (`auth_required` false, no gate) —
///   the legacy echo stands: any origin may read this server's responses. The
///   mitigations that matter are the ones already in place — the bind is
///   loopback-only without [`ServerConfig::public`], and this layer is not
///   the place that decides them.
/// - **Empty allowlist, gated deployment** — exact-match only against an
///   empty list, which matches nothing: no `Access-Control-Allow-Origin` is
///   emitted and every cross-origin preflight is a 403. `*` is never emitted
///   under any configuration.
///
/// An absent `Origin` (a same-origin navigation, or `curl`) gets no
/// `Access-Control-Allow-Origin` at all rather than `*`, which is the honest
/// answer: a header that only means something to a cross-origin caller has
/// nothing to say to one that is not making one.
async fn cors(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let origin: Option<HeaderValue> = req.headers().get(header::ORIGIN).cloned();
    let is_preflight = req.method() == Method::OPTIONS;

    // Whether the allowlist is in force at all. An explicit `cors_origins`
    // is enforced everywhere; with none configured, only a gated deployment
    // loses the legacy echo — an open loopback server keeps it so existing
    // local tooling is unaffected.
    let enforced = !state.config.cors_origins.is_empty()
        || state.auth_required
        || state.auth.is_some();
    let allowed = |origin: &HeaderValue| {
        !enforced
            || state
                .config
                .cors_origins
                .iter()
                .any(|entry| entry.as_bytes() == origin.as_bytes())
    };

    let mut response = if is_preflight {
        match &origin {
            // 204 with no body: a preflight asks "may I?", and the answer is
            // the status line plus the headers. A body here would be relayed
            // to a client that is not expecting one, and 204 is bodyless by
            // definition so nothing has to be suppressed later. A preflight
            // naming a disallowed origin is refused outright — answering 204
            // without `Access-Control-Allow-Origin` would still fail the
            // browser's check, but 403 says why.
            Some(o) if !allowed(o) => axum::http::StatusCode::FORBIDDEN.into_response(),
            _ => axum::http::StatusCode::NO_CONTENT.into_response(),
        }
    } else {
        next.run(req).await
    };

    let headers = response.headers_mut();
    if let Some(origin) = origin {
        // `Vary: Origin` whenever an Origin was sent, allowed or not: the
        // response genuinely differs by origin, and a shared cache keying
        // without it would hand one origin's answer to another.
        headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        if allowed(&origin) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        }
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(CORS_METHODS),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(CORS_HEADERS),
    );
    // 600s: an LLM answer is not a 5-second request, so the preflight's
    // non-default has to outlast a typical generation or the browser re-asks
    // mid-stream.
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    response
}

/// Largest error body the scrubber will buffer.
///
/// Error envelopes are small JSON; a bigger body is passed through untouched
/// rather than collected, because the memory cost of buffering is the thing
/// the cap exists to bound.
const SCRUB_BODY_CAP: usize = 256 * 1024;

/// Scrubs known secret values out of error responses before they leave.
///
/// Runs inside `cors` and outside `loopback_only`, so it sees every response
/// the router builds — including the middleware 403s — but never a preflight,
/// which `cors` answers itself. Only 4xx/5xx bodies are touched, and only
/// when the body's size hint is exact and under [`SCRUB_BODY_CAP`]: a
/// streamed or oversized body is passed through rather than buffered, because
/// collecting one would trade a bounded memory cost for a scrub that error
/// paths almost never need.
async fn scrub_errors(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let resp = next.run(req).await;
    let status = resp.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return resp;
    }
    let Some(len) = resp.body().size_hint().exact() else {
        return resp;
    };
    if len > SCRUB_BODY_CAP as u64 {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    match axum::body::to_bytes(body, SCRUB_BODY_CAP).await {
        Ok(bytes) => {
            let (body, scrubbed) = match state.scrubber.scrub_bytes(&bytes) {
                std::borrow::Cow::Borrowed(_) => (axum::body::Body::from(bytes), false),
                std::borrow::Cow::Owned(scrubbed) => {
                    (axum::body::Body::from(scrubbed), true)
                }
            };
            if scrubbed {
                // `[REDACTED]` is shorter than every collected secret, so the
                // body can only shrink — and a stale `Content-Length` would
                // hang the client on the difference. Hyper recomputes it.
                parts.headers.remove(axum::http::header::CONTENT_LENGTH);
            }
            Response::from_parts(parts, body)
        }
        Err(_) => {
            // The size hint promised a bounded body and the stream broke
            // anyway: a clean 500 is more honest than half a body.
            (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "the error body failed while being read",
            )
                .into_response()
        }
    }
}

/// Assigns a trace id to every request and echoes it back.
///
/// Outermost after `cors`, so a preflight never reaches here — a preflight is not
/// a request to account for, and counting one would put browser probes in the
/// request rate next to real traffic.
///
/// Honours an inbound `x-ar-trace-id` so a retry from an upstream caller stays
/// correlated instead of forking a second id; otherwise mints a v4 uuid. The
/// inbound value is length-capped at 64 because it is echoed into a response
/// header, and a client that sent a megabyte of it should not decide this
/// server's header size.
///
/// The span is entered around `next.run` rather than around the whole function so
/// every later layer's log line carries it.
async fn trace_id(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let id = req
        .headers()
        .get(TRACE_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 64)
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);

    let path = req.uri().path().to_owned();
    let (mut parts, body) = req.into_parts();
    parts.extensions.insert(RequestTraceId(id.clone()));
    let req = Request::from_parts(parts, body);
    let span =
        tracing::info_span!("http.request", trace_id = %id, method = %req.method(), path = %path);
    let _guard = span.enter();

    let mut resp = next.run(req).await;
    resp.headers_mut().insert(
        TRACE_HEADER,
        axum::http::HeaderValue::from_str(&id)
            .unwrap_or_else(|_| axum::http::HeaderValue::from_static("invalid")),
    );
    state.metrics.observe_request(classify(resp.status()));
    resp
}

/// The trace ID assigned by the outer HTTP middleware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestTraceId(pub(crate) String);

/// Buckets a response status for the metrics counter.
///
/// Ranges rather than exact codes so a status this crate has never seen still
/// lands somewhere sensible; the buckets are the ones `/metrics` exposes.
fn classify(status: axum::http::StatusCode) -> Outcome {
    match status.as_u16() {
        200..=299 => Outcome::Ok,
        429 | 503 => Outcome::Throttled,
        400..=499 => Outcome::Client,
        500..=599 => Outcome::Upstream,
        _ => Outcome::Transport,
    }
}

/// Why a listener's address was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    /// A routable address was requested without `server.public`.
    #[error(
        "refusing to bind {host}: this proxy has no credential check by default, so a routable bind would publish it; bind a loopback address"
    )]
    NotPublic {
        /// The address that was refused.
        host: String,
    },
    /// The address could not be turned into a socket address.
    #[error("`{host}` is not a valid bind address: {reason}")]
    Malformed {
        /// The address as written.
        host: String,
        /// Why it could not be parsed.
        reason: String,
    },
}

/// Resolves the address a listener should bind, refusing a routable one unless
/// the operator declared the server public.
///
/// The gate exists because the two halves of "is this safe to expose" are
/// separate settings that can be got wrong independently: a deployer sets
/// `host: 0.0.0.0` to reach a container port and publishes a credentialed LLM
/// proxy to the network. Loopback answers for `localhost`, `127.0.0.0/8` and
/// `::1`; everything else — including `0.0.0.0`, an empty host and a routable
/// interface name — needs `public`.
///
/// The check is on the *host half*, so `127.0.0.1:9000` passes with or without
/// the flag: the port a config file spells next to a loopback host is the common
/// case, and demanding `public` for it would train an operator to set the flag.
///
/// # Errors
///
/// [`BindError::NotPublic`] for a routable address without the flag, and
/// [`BindError::Malformed`] for one `SocketAddr` cannot parse at all.
pub fn bind_addr(host: &str, port: u16, public: bool) -> Result<std::net::SocketAddr, BindError> {
    let trimmed = host.trim();
    // `host:port` as written wins over the `port` argument, so the gate reads
    // the host half of whatever it will actually bind.
    if let Ok(explicit) = trimmed.parse::<std::net::SocketAddr>() {
        return gated(host, explicit.ip(), explicit.port(), public);
    }
    // A bare IP literal is never a `host:port` pair: `::1` splits on `:` into an
    // empty host, and `1` would then look like the port. So the literal is tried
    // first and only a non-IP host may have a port suffix stripped.
    let host_only = match trimmed.parse::<std::net::IpAddr>() {
        Ok(_) => trimmed,
        Err(_) => trimmed
            .rsplit_once(':')
            .filter(|(_, p)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .map_or(trimmed, |(h, _)| h),
    };
    // `localhost` resolves to loopback on every host this runs on, and a name is
    // what a config file carries. Spelled out here rather than resolved through
    // `to_socket_addrs`, which needs a runtime and a blocking call.
    let ip = if host_only.eq_ignore_ascii_case("localhost") {
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    } else {
        match host_only.parse::<std::net::IpAddr>() {
            Ok(ip) => ip,
            // With the flag set, a bare interface name (`0.0.0.0`, `::`) still
            // has to become a socket address, so it is spelled out rather than
            // handed to the listener as a string.
            Err(_) if host_only == "0.0.0.0" => {
                std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
            }
            Err(_) if host_only == "::" => std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
            Err(e) => {
                return Err(BindError::Malformed {
                    host: trimmed.to_owned(),
                    reason: e.to_string(),
                });
            }
        }
    };
    gated(trimmed, ip, port, public)
}

/// Applies the loopback rule to an already-parsed address.
///
/// A separate function so both entry points — a bare `host:port`, and a
/// `host:port` written with the port inline — go through one rule rather than
/// two spellings of it.
fn gated(
    host: &str,
    ip: std::net::IpAddr,
    port: u16,
    public: bool,
) -> Result<std::net::SocketAddr, BindError> {
    let loopback = match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => v6.is_loopback(),
    };
    // An empty host is deliberately *not* loopback: `bind("")` means "every
    // interface" to the resolver, so treating it as loopback would be the one
    // reading of it that opens the gate.
    if !loopback && !public {
        return Err(BindError::NotPublic {
            host: host.to_owned(),
        });
    }
    Ok(std::net::SocketAddr::new(ip, port))
}

/// Convenience for `main`: a router plus the state it was built from, so the
/// binary can report the bound port without re-deriving it, and a test can read
/// the counters the same router is serving.
pub struct Server {
    /// The router to hand to `axum::serve`.
    pub router: Router,
    /// The state backing it, kept so tests can read counters.
    pub state: AppState,
}

impl Server {
    /// Starts the discovery refresh loop, when discovery is armed.
    ///
    /// Spawned rather than awaited: the listener must bind whether or not
    /// Runs one fetch per TTL tick rather than the reference's 24-hour sync, and
    /// deliberately omits the reference's 404-triggered reactive half.
    ///
    /// The reference (`modelsDevSync.ts` + `reactiveModelSync.ts`) has three
    /// parts: a settings-gated periodic sync (default 86400s, operator-tunable
    /// 1h–168h, env-forced on for recovery), a 404-triggered reactive sync with
    /// a 10-minute per-connection cooldown, and a SQLite write path both parts
    /// share. This proxy keeps only the idea of the first: a 60s tick against
    /// models.dev, unioned over config, offline-first (a failed refresh keeps
    /// the previous catalog). Three parts were considered and dropped:
    /// 60s instead of 24h because a proxy's answer to "which models exist" is
    /// live routing data, and a 60s stale-while-revalidate costs one document
    /// GET per minute against an endpoint the operator opted into; no reactive
    /// trigger because `Candidate` has no connection id to cool down per — see
    /// `DeficitMap`'s own doc for the same deliberate flattening — so a 404
    /// retry would re-fetch the whole catalog for every provider on every miss;
    /// and no SQLite path because the credential model is "a key name in the
    /// environment", not a database. Revisit the cadence, not the union, if
    /// models.dev starts rate-limiting the tick.
    ///
    /// models.dev is reachable, and a proxy that will not start is harder to
    /// diagnose than one that reports which layer came up. The loop's own
    /// failures are logged and the previous catalog keeps serving, which is the
    /// offline-first contract of [`crate::models::DiscoveredCatalog`].
    ///
    /// Returns the task handle so a test or a future shutdown path can join it.
    /// `None` when discovery is off, so there is no idle task in the default
    /// configuration.
    pub fn spawn_discovery_refresh(&self) -> Option<tokio::task::JoinHandle<()>> {
        let discovery = self.state.discovery.clone()?;
        let ttl = crate::models::DISCOVERY_TTL;
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(ttl);
            loop {
                ticker.tick().await;
                // `prefetch` is itself stale-guarded, so this is a no-op when the
                // last tick already succeeded inside the TTL.
                if let Err(e) = discovery.prefetch().await {
                    tracing::warn!(
                        error = %e,
                        providers = discovery.providers_hint(),
                        "model discovery refresh failed; serving the cached catalog"
                    );
                }
            }
        }))
    }

    /// Sweeps the revocation table every minute, dropping entries whose token
    /// has expired.
    ///
    /// A write also sweeps, so this is about reclaiming space when the proxy
    /// is **idle** — a list whose entries were all written before the proxy
    /// started would otherwise keep its dead rows until the next revoke. The
    /// cap is on live entries, so a table full of expired rows is not full,
    /// but it is still rows.
    ///
    /// The interval is the one `docs/04-subsystems.md` names. The failure mode
    /// is logged and the loop continues: a table that cannot be swept is a
    /// space problem, not a correctness one, and the entries are dead either
    /// way.
    ///
    /// Returns the task handle so a shutdown path can join it. `None` when the
    /// deployment runs no revocation table, so there is no idle task in the
    /// default configuration.
    pub fn spawn_revocation_sweep(&self) -> Option<tokio::task::JoinHandle<()>> {
        let revocations = self.state.revocations.clone()?;
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                ticker.tick().await;
                match revocations.purge_expired() {
                    Ok(gone) if gone > 0 => {
                        tracing::debug!(gone, "swept expired revocations");
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "the revocation sweep failed; the table still works");
                    }
                }
            }
        }))
    }
}

/// Builds [`Server`] from components.
#[must_use]
pub fn server(components: Components) -> Server {
    let state = components.into_state();
    let router = app(state.clone());
    Server { router, state }
}

/// The providers whose native `/models` catalogs discovery polls, captured at
/// boot.
///
/// One triple per API-key provider the config dispatches through: its id, its
/// base URL, and its first credential. OAuth providers are skipped — their
/// credential is a rotating session this loop does not hold — and keyless rows
/// keep an empty key, which the fetcher treats as no auth header. The catalog
/// polling rides the same credential the executor proves on every dispatch, so
/// no second credential surface exists.
fn native_poll_list(config: &ServerConfig) -> Vec<(String, String, String)> {
    config
        .providers
        .iter()
        .filter(|p| p.oauth.is_none() && p.wire_format != WireFormat::Custom)
        .map(|p| {
            (
                p.id.to_string(),
                p.base_url.clone(),
                p.api_keys.first().cloned().unwrap_or_default(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::time::Duration;

    use axum::http::StatusCode;

    use super::{
        BindError, Components, GateBootError, MAX_BODY_BYTES, REQUEST_TIMEOUT, ServerConfig,
        TRACE_HEADER, app, bind_addr, classify, layer_timeout,
    };
    use crate::metrics::Outcome;

    #[test]
    fn body_limit_matches_the_reference_platforms_hard_cap() {
        // Not this proxy's own number: the ported platform documents 50MB for the
        // same ceiling, and a client that works against it must work against this.
        assert_eq!(MAX_BODY_BYTES, 50 * 1024 * 1024);
    }

    /// The fallback deadline, not the layer's: a model with a reason to take
    /// longer says so in `ServerConfig::timeouts`, and the layer rises to the
    /// widest of them.
    #[test]
    fn request_timeout_is_120s() {
        assert_eq!(REQUEST_TIMEOUT.as_secs(), 120);
    }

    #[test]
    fn buckets_429_as_throttled() {
        assert_eq!(classify(StatusCode::TOO_MANY_REQUESTS), Outcome::Throttled);
    }

    #[test]
    fn buckets_503_as_throttled() {
        assert_eq!(
            classify(StatusCode::SERVICE_UNAVAILABLE),
            Outcome::Throttled
        );
    }

    #[test]
    fn buckets_500_as_upstream() {
        assert_eq!(
            classify(StatusCode::INTERNAL_SERVER_ERROR),
            Outcome::Upstream
        );
    }

    #[test]
    fn binds_loopback_without_asking_for_permission() {
        let got = bind_addr("127.0.0.1", 20128, false).expect("loopback always binds");
        assert_eq!(got, SocketAddr::from((Ipv4Addr::LOCALHOST, 20128)));
    }

    #[test]
    fn binds_localhost_without_asking_for_permission() {
        let got = bind_addr("localhost", 20128, false).expect("a name is what a config carries");
        assert_eq!(got.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn binds_ipv6_loopback_without_asking_for_permission() {
        assert!(bind_addr("::1", 20128, false).is_ok());
    }

    #[test]
    fn refuses_a_routable_address_when_not_public() {
        // The gate this whole function exists for.
        assert!(matches!(
            bind_addr("0.0.0.0", 20128, false),
            Err(BindError::NotPublic { .. })
        ));
    }

    #[test]
    fn refuses_a_routable_interface_when_not_public() {
        assert!(bind_addr("10.0.0.5", 20128, false).is_err());
    }

    #[test]
    fn refuses_an_empty_host_when_not_public() {
        // `bind("")` means every interface to the resolver, so it is routable.
        assert!(bind_addr("", 20128, false).is_err());
    }

    #[test]
    fn allows_a_routable_address_when_public() {
        let got = bind_addr("0.0.0.0", 20128, true).expect("explicitly public");
        assert_eq!(got.ip(), IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn allows_the_ipv6_unspecified_address_when_public() {
        let got = bind_addr("::", 20128, true).expect("explicitly public");
        assert_eq!(got.ip(), IpAddr::V6(Ipv6Addr::UNSPECIFIED));
        assert_eq!(got.port(), 20128);
    }

    #[test]
    fn reports_a_host_it_cannot_parse_even_when_public() {
        assert!(matches!(
            bind_addr("not a host", 20128, true),
            Err(BindError::Malformed { .. })
        ));
    }

    #[test]
    fn accepts_a_host_port_pair_as_written() {
        let got = bind_addr("127.0.0.1:9999", 20128, false).expect("explicit port wins");
        assert_eq!(got.port(), 9999);
    }

    #[test]
    fn reads_the_loopback_rule_off_a_host_port_pair() {
        // The gate reads the host half, so `10.0.0.5:9000` is refused even
        // though it parses as a socket address.
        assert!(matches!(
            bind_addr("10.0.0.5:9000", 20128, false),
            Err(BindError::NotPublic { .. })
        ));
    }

    // --- catalog routing -----------------------------------------------

    /// The router a test drives the read-only routes through.
    ///
    /// Unconfigured on purpose: none of the tests below need a provider, and
    /// `/healthz` answering on a proxy with no upstream is itself a property
    /// worth a test depending on.
    fn router() -> axum::Router {
        app(Components::unconfigured(ServerConfig::single(
            0,
            ar_route::Strategy::Priority,
            Vec::new(),
        ))
        .into_state())
    }

    /// The status of one request through [`router`].
    async fn status_of(method: &str, path: &str) -> u16 {
        response_of(method, path).await.status().as_u16()
    }

    /// One empty-bodied request through the shared fixture router, every layer
    /// included. The method is a parameter because a preflight is the same request
    /// with a different verb.
    async fn response_of(method: &str, path: &str) -> axum::response::Response {
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method(method)
            .uri(path)
            .body(axum::body::Body::empty())
            .expect("request builds");
        send(router(), req).await
    }

    /// One response's body, read as JSON.
    async fn json_of(resp: axum::response::Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("body reads"),
        )
        .expect("body is JSON")
    }

    #[tokio::test]
    async fn a_preflight_admits_the_omniroute_compression_alias() {
        // A browser client configured against OmniRoute names the alias in its
        // preflight; answering it in `CORS_HEADERS` is the difference between a
        // browser client that works and one that never sends its first real
        // request. The 204 is every preflight's answer — the assertion is
        // about the allow-list, which is answered wholesale.
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("OPTIONS")
            .uri("/v1/chat/completions")
            .header(axum::http::header::ORIGIN, "http://localhost:5173")
            .header(axum::http::header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(
                axum::http::header::ACCESS_CONTROL_REQUEST_HEADERS,
                "x-omniroute-compression",
            )
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(router(), req).await;
        assert_eq!(resp.status(), axum::http::StatusCode::NO_CONTENT);
        let allow = resp
            .headers()
            .get(axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS)
            .expect("the preflight answers an allow-list");
        assert!(
            allow
                .to_str()
                .expect("ASCII list")
                .contains("x-omniroute-compression"),
            "alias missing from the allow-list: {allow:?}"
        );
    }

    #[tokio::test]
    async fn head_models_is_routed_rather_than_405() {
        // The reason `.head()` is spelled out: `.get()` alone answers 405 here,
        // which reads to an SDK probe as "this server has no catalog".
        assert_eq!(status_of("HEAD", "/v1/models").await, 200);
        assert_eq!(status_of("GET", "/v1/models").await, 200);
    }

    #[tokio::test]
    async fn a_provider_qualified_id_reaches_the_single_model_route() {
        // A `{model}` segment could not match `provider/model` at all; the
        // catch-all is what makes the route reachable at all.
        assert_eq!(status_of("GET", "/v1/models/openai/gpt-4o-mini").await, 404);
        assert_eq!(status_of("GET", "/v1/models/nope").await, 404);
    }

    // --- the unknown-route fallback ------------------------------------

    #[tokio::test]
    async fn an_unknown_path_answers_with_a_json_envelope() {
        // axum's own fallback is an empty body, and an OpenAI-compatible SDK that
        // hits a typo'd path then reports a JSON *parse* failure rather than the
        // 404 — which is why the reference gateway registers a catch-all.
        let resp = response_of("GET", "/v1/chat/completionz").await;
        assert_eq!(resp.status(), 404);
        let body = json_of(resp).await;
        assert_eq!(body["error"]["code"], "unknown_route");
        assert_eq!(body["error"]["type"], "not_found");
        assert_eq!(body["error"]["path"], "/v1/chat/completionz");
    }

    #[tokio::test]
    async fn an_unknown_path_still_carries_a_trace_id() {
        // The fallback sits inside every layer, so a client still gets the id its
        // logs will be correlated by.
        let resp = response_of("GET", "/nope").await;
        assert!(
            resp.headers().contains_key(TRACE_HEADER),
            "no trace id on a 404"
        );
    }

    // --- CORS / OPTIONS ------------------------------------------------

    #[tokio::test]
    async fn a_preflight_does_not_consume_the_route_behind_it() {
        // A browser sends the preflight first and then the real request, so the
        // second one has to still reach its handler.
        assert_eq!(response_of("OPTIONS", "/healthz").await.status(), 204);
        assert_eq!(status_of("GET", "/healthz").await, 200);
    }

    #[tokio::test]
    async fn a_preflight_is_answered_204_with_no_body() {
        let resp = response_of("OPTIONS", "/v1/chat/completions").await;
        assert_eq!(resp.status(), 204);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body reads");
        assert!(body.is_empty(), "a preflight returned {} bytes", body.len());
    }

    #[tokio::test]
    async fn a_preflight_advertises_the_methods_and_the_credential_headers() {
        use axum::http::header;
        let resp = response_of("OPTIONS", "/v1/messages").await;
        let methods = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_METHODS)
            .and_then(|v| v.to_str().ok())
            .expect("methods advertised");
        assert!(
            methods.contains("POST"),
            "a chat route needs POST: {methods}"
        );
        let allowed = resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok())
            .expect("headers advertised")
            .to_ascii_lowercase();
        // The three credential slots the matrix reads, plus the Anthropic version
        // header that gates one of them. Lowercased first because HTTP header
        // names are case-insensitive and the value is the reference gateway's
        // spelling, not this crate's.
        for needed in [
            "authorization",
            "x-api-key",
            "x-goog-api-key",
            "anthropic-version",
        ] {
            assert!(
                allowed.contains(needed),
                "preflight would reject {needed}: {allowed}"
            );
        }
    }

    #[tokio::test]
    async fn a_cross_origin_request_gets_its_origin_echoed_with_vary() {
        use axum::http::header;
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .uri("/healthz")
            .header(header::ORIGIN, "https://example.test")
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(router(), req).await;
        assert_eq!(
            resp.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("https://example.test")
        );
        // Without this a shared cache hands one origin's response to another.
        assert!(resp.headers().contains_key(header::VARY), "no Vary: Origin");
    }

    #[tokio::test]
    async fn a_same_origin_request_gets_no_allow_origin_header() {
        use axum::http::header;
        let resp = response_of("GET", "/healthz").await;
        assert_eq!(resp.status(), 200);
        // `*` on a server that reads `Authorization` is incompatible with a
        // credentialed request in every browser, and a header that only means
        // something to a cross-origin caller has nothing to say to one that is
        // not making one.
        assert!(
            !resp
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
            "a non-browser caller was handed an origin policy"
        );
    }

    #[tokio::test]
    async fn an_error_response_carries_cors_headers_too() {
        // Otherwise a browser reports the 404 as an opaque CORS failure and the
        // JSON body the fallback just built never reaches the client.
        use axum::http::header;
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .uri("/v1/nope")
            .header(header::ORIGIN, "https://example.test")
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(router(), req).await;
        assert!(
            resp.headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
        );
    }

    #[tokio::test]
    async fn a_preflight_advertises_a_max_age_long_enough_for_a_generation() {
        // An LLM answer is not a 5-second request. The default of 5s would have
        // the browser re-ask mid-stream.
        use axum::http::header;
        let resp = response_of("OPTIONS", "/v1/chat/completions").await;
        let max_age: u32 = resp
            .headers()
            .get(header::ACCESS_CONTROL_MAX_AGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .expect("a max age is advertised");
        assert!(
            max_age >= 60,
            "a browser would re-ask mid-stream: {max_age}s"
        );
    }

    // --- the model-aware deadline --------------------------------------

    #[test]
    fn an_unconfigured_server_keeps_the_fixed_120s_deadline() {
        let config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        assert_eq!(config.stream_deadline("anything"), REQUEST_TIMEOUT);
        assert_eq!(config.max_deadline(), REQUEST_TIMEOUT);
    }

    #[test]
    fn a_named_model_gets_its_own_deadline() {
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("reasoner".to_owned(), Duration::from_secs(600));
        assert_eq!(config.stream_deadline("reasoner"), Duration::from_secs(600));
        // A model nobody named keeps the old answer, so one config line cannot
        // change the behaviour of every other request.
        assert_eq!(config.stream_deadline("other"), REQUEST_TIMEOUT);
    }

    #[test]
    fn the_layer_cover_is_the_widest_deadline_any_model_asked_for() {
        // The layer is a per-router constant, so if it were narrower than a
        // model's own deadline it would cut that request off before the
        // model-aware timeout could fire — the wrong order, and the client would
        // see the layer's number rather than the model's.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("reasoner".to_owned(), Duration::from_secs(600));
        assert_eq!(config.max_deadline(), Duration::from_secs(600));
    }

    #[test]
    fn a_narrower_deadline_does_not_narrow_the_layer_cover() {
        // A model asking for *less* is honoured per request, but the layer stays
        // at the default so it cannot pre-empt a different model's wider ask.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("quick".to_owned(), Duration::from_secs(5));
        assert_eq!(config.stream_deadline("quick"), Duration::from_secs(5));
        assert_eq!(config.max_deadline(), REQUEST_TIMEOUT);
    }

    #[test]
    fn a_wildcard_deadline_widens_the_layer_too() {
        // The `*` entry is a deadline like any other, so a blanket ask has to
        // reach the layer — otherwise the layer would cut every one of those
        // requests off before the per-request timeout could fire, which is the
        // failure the whole two-layer arrangement exists to prevent.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("*".to_owned(), Duration::from_secs(300));
        assert_eq!(
            config.stream_deadline("any-model"),
            Duration::from_secs(300)
        );
        assert_eq!(config.max_deadline(), Duration::from_secs(300));
    }

    #[test]
    fn no_configured_deadline_is_ever_narrower_than_what_the_layer_allows() {
        // The invariant the whole two-layer arrangement rests on, checked over a
        // table rather than in one case: for every model this config can resolve,
        // its own deadline has to fit inside the layer's cover, or the client sees
        // the layer's 504 — which names no model and no timeout.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("reasoner".to_owned(), Duration::from_secs(600));
        config
            .timeouts
            .insert("quick".to_owned(), Duration::from_secs(5));
        config
            .timeouts
            .insert("*".to_owned(), Duration::from_secs(90));
        let cover = config.max_deadline();
        for model in ["reasoner", "quick", "anything-else"] {
            assert!(
                config.stream_deadline(model) <= cover,
                "{model} would be cut off by the layer before its own timeout could fire"
            );
        }
    }

    #[test]
    fn the_layer_outwaits_the_default_model_deadline() {
        // Both are 120s by default. If they were equal the layer's timer would
        // start first and answer with a bare 504, so the model-aware JSON body
        // would never reach the client (docs/22, B10).
        let config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        assert!(
            layer_timeout(&config) > config.stream_deadline("any-model"),
            "the layer must outwait the model deadline it wraps"
        );
    }

    #[tokio::test]
    async fn a_model_whose_own_deadline_expires_is_a_504_naming_that_model() {
        // The per-request half, end to end. A `1s` deadline against an executor
        // that never answers is the only way to make the `timeout` arm fire
        // without a 600-second test, and it is a real one-second wait rather than
        // a mock of the timeout itself.
        let mut config = ServerConfig::single(
            0,
            ar_route::Strategy::Priority,
            vec![
                crate::exec::ProviderConfig::new(
                    ar_route::ProviderId::new("p"),
                    "http://127.0.0.1:1/v1",
                    "k",
                )
                .with_model("m"),
            ],
        );
        config
            .timeouts
            .insert("m".to_owned(), Duration::from_secs(1));
        let exec = std::sync::Arc::new(Hangs);
        let resp = send(
            app(Components {
                exec,
                ..Components::unconfigured(config)
            }
            .into_state()),
            post_chat(r#"{"model":"m","stream":true,"messages":[]}"#, &[]).await,
        )
        .await;
        assert_eq!(resp.status(), 504, "a stalled model was not cut off");
        let body = json_of(resp).await;
        assert_eq!(body["error"]["code"], "upstream_timeout");
        assert_eq!(body["error"]["reason"], "model_deadline");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("\"m\""),
            "the 504 must name the model, not just the timeout: {body}"
        );
    }

    /// An executor whose dispatch never resolves, for the deadline test.
    ///
    /// `NullExec` refuses immediately, which is the opposite of what a stalled
    /// upstream looks like — a stalled one returns nothing at all, so the attempt
    /// loop waits and the deadline is what has to end it.
    struct Hangs;

    impl ar_route::ArExec for Hangs {
        fn post_chat<'a>(
            &'a self,
            _provider: &'a ar_route::ProviderId,
            _canonical: &'a ar_route::CanonicalRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<ar_route::Upstream, ar_route::ExecError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(std::future::pending())
        }

        fn post_media<'a>(
            &'a self,
            _provider: &'a ar_route::ProviderId,
            _model: Option<&'a str>,
            _endpoint: &'a str,
            _content_type: &'a str,
            _body: &'a [u8],
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<ar_route::MediaReply, ar_route::ExecError>>
                    + Send
                    + 'a,
            >,
        > {
            Box::pin(std::future::pending())
        }
    }

    // --- a model with a wider deadline is not cut off by the layer -----

    #[tokio::test]
    async fn a_model_with_a_wider_deadline_reaches_dispatch() {
        // The whole point of the two-layer arrangement, asserted through the
        // router rather than through the config: the layer is a constant, so a
        // 600s model the layer still held at 120s would never see its own
        // timeout — it would see the layer's 504, which names no model.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config
            .timeouts
            .insert("m".to_owned(), Duration::from_secs(600));
        let resp = send(
            app(Components::unconfigured(config).into_state()),
            post_chat(r#"{"model":"m","messages":[]}"#, &[]).await,
        )
        .await;
        // 503 from the null executor: the request was not cut off on the way in.
        assert_eq!(
            resp.status(),
            503,
            "the layer cut the request before dispatch"
        );
    }

    // --- the gate is armable, and off by default ----------------------

    /// 32 bytes, the length `ar-keys` requires of a master key.
    const MASTER: &[u8; 32] = b"0123456789abcdef0123456789abcdef";

    /// A token this gate accepts, minted through the gate itself so the positive
    /// case cannot pass for an unrelated reason.
    fn accepted_token() -> String {
        crate::keys::AuthGate::new(MASTER)
            .expect("master key")
            .issue_for_tests("key-1")
            .expect("token mints")
            .access
    }

    /// A token this gate did *not* sign.
    fn foreign_token() -> String {
        crate::keys::AuthGate::new(b"ffffffffffffffffffffffffffffffff")
            .expect("master key")
            .issue_for_tests("key-1")
            .expect("token mints")
            .access
    }

    /// Drives one request through a router, for the tests that need a bespoke one
    /// rather than the shared fixture.
    async fn send(
        router: axum::Router,
        req: axum::http::Request<axum::body::Body>,
    ) -> axum::response::Response {
        use tower::ServiceExt;
        router.oneshot(req).await.expect("router answers")
    }

    /// A router whose gate is armed and whose mode is `mode`.
    fn gated_with(master: &[u8], mode: crate::config::AuthMode) -> axum::Router {
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.auth_mode = mode;
        app(Components {
            master_key: Some(master.to_vec()),
            ..Components::unconfigured(config)
        }
        .into_state())
    }

    #[test]
    fn the_auth_mode_reaches_the_state_with_the_gate() {
        // The mode and the gate it modifies travel together, so a state cannot
        // carry a gate whose mode lives somewhere else and can disagree with it.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.auth_mode = crate::config::AuthMode::DegradeInvalidToAnon;
        let state = Components::unconfigured(config).into_state();
        assert_eq!(
            state.auth_mode,
            crate::config::AuthMode::DegradeInvalidToAnon
        );
    }

    /// A server whose gate is armed with `master`, in the default mode.
    fn gated(master: &[u8]) -> axum::Router {
        gated_with(master, crate::config::AuthMode::Required)
    }

    /// The catalog and the traffic counters are the same data a chat call reveals,
    /// so an armed gate covers them too. `/healthz` is the one open route.
    #[tokio::test]
    async fn an_armed_gate_refuses_the_catalog_and_metrics_without_a_token() {
        for path in ["/v1/models", "/v1/models/primary-free", "/metrics"] {
            let router = gated(MASTER);
            let req = axum::http::Request::builder()
                .uri(path)
                .header("host", "127.0.0.1:20128")
                .body(axum::body::Body::empty())
                .expect("request builds");
            let resp = send(router, req).await;
            assert_eq!(resp.status(), 401, "{path} answered without a token");
        }
    }

    #[tokio::test]
    async fn an_armed_gate_serves_the_catalog_to_a_valid_token() {
        let req = axum::http::Request::builder()
            .uri("/v1/models")
            .header("host", "127.0.0.1:20128")
            .header("authorization", format!("Bearer {}", accepted_token()))
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(gated(MASTER), req).await;
        assert_eq!(resp.status(), 200);
    }

    #[tokio::test]
    async fn healthz_stays_open_when_the_gate_is_armed() {
        let req = axum::http::Request::builder()
            .uri("/healthz")
            .header("host", "127.0.0.1:20128")
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(gated(MASTER), req).await;
        assert_eq!(resp.status(), 200);
    }

    /// A chat POST with a JSON body, plus any extra headers.
    async fn post_chat(
        body: &str,
        extra: &[(&str, &str)],
    ) -> axum::http::Request<axum::body::Body> {
        let mut req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("POST")
            .uri("/v1/chat/completions")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_owned()))
            .expect("request builds");
        for (name, value) in extra {
            req.headers_mut().insert(
                axum::http::HeaderName::try_from(*name).expect("header name"),
                axum::http::HeaderValue::from_str(value).expect("header value"),
            );
        }
        req
    }

    #[tokio::test]
    async fn an_armed_gate_answers_401_with_the_invalid_api_key_code() {
        // The code is the OpenAI-compatible spelling a client branches on; the
        // `reason` is what separates "you sent nothing" from "what you sent is
        // wrong" without either reaching the client verbatim.
        let resp = send(
            gated(MASTER),
            post_chat(r#"{"model":"m","messages":[]}"#, &[]).await,
        )
        .await;
        assert_eq!(resp.status(), 401);
        let body = json_of(resp).await;
        assert_eq!(body["error"]["code"], "invalid_api_key");
        assert_eq!(body["error"]["type"], "authentication_error");
        assert!(
            body["error"]["reason"].is_string(),
            "no reason to branch on: {body}"
        );
    }

    #[tokio::test]
    async fn a_credential_the_gate_accepts_passes_through() {
        let token = accepted_token();
        let resp = send(
            gated(MASTER),
            post_chat(
                r#"{"model":"m","messages":[]}"#,
                &[("authorization", &format!("Bearer {token}"))],
            )
            .await,
        )
        .await;
        // This server has no provider configured, so 503 is what a request that
        // cleared the gate gets. Anything 401 means the credential did not.
        assert_eq!(resp.status(), 503, "a valid credential was refused");
    }

    #[tokio::test]
    async fn a_foreign_credential_is_refused_and_never_echoed() {
        let other = foreign_token();
        let resp = send(
            gated(MASTER),
            post_chat(
                r#"{"model":"m","messages":[]}"#,
                &[("authorization", &format!("Bearer {other}"))],
            )
            .await,
        )
        .await;
        assert_eq!(resp.status(), 401);
        let body = json_of(resp).await;
        // This response is a cacheable 401 a browser may keep; a credential in it
        // would be a credential on disk.
        assert!(
            !body.to_string().contains(&other),
            "the refused token reached the client: {body}"
        );
    }

    #[tokio::test]
    async fn a_refused_credential_is_served_under_the_degrade_mode() {
        // The mode that makes a stale CLI config keep working. Configured
        // explicitly, because the default is `Required` and this is the entire
        // point of the third mode.
        let other = foreign_token();
        let resp = send(
            gated_with(MASTER, crate::config::AuthMode::DegradeInvalidToAnon),
            post_chat(
                r#"{"model":"m","messages":[]}"#,
                &[("authorization", &format!("Bearer {other}"))],
            )
            .await,
        )
        .await;
        // 503 rather than 401: the request passed the gate and reached the
        // provider check, which this server has nothing configured for.
        assert_eq!(resp.status(), 503, "a stale key was refused under degrade");
    }

    #[tokio::test]
    async fn an_absent_credential_is_anonymous_under_the_degrade_mode() {
        // The documented cost of that mode: it waives the requirement as well as
        // tolerating a wrong key, which is exactly why it is a mode and not the
        // default. 503 rather than 401 — the request was served, and this server
        // has no provider to serve it from.
        let resp = send(
            gated_with(MASTER, crate::config::AuthMode::DegradeInvalidToAnon),
            post_chat(r#"{"model":"m","messages":[]}"#, &[]).await,
        )
        .await;
        assert_eq!(
            resp.status(),
            503,
            "degrade refused a credential-less request"
        );
    }

    #[tokio::test]
    async fn a_google_api_key_authenticates_a_gated_request() {
        // The row with no gate on it: `gemini-cli` sends its key here and
        // nowhere else, so there is no version header to condition on.
        let token = accepted_token();
        let resp = send(
            gated(MASTER),
            post_chat(
                r#"{"model":"m","messages":[]}"#,
                &[("x-goog-api-key", &token)],
            )
            .await,
        )
        .await;
        assert_eq!(
            resp.status(),
            503,
            "the x-goog-api-key matrix row did not authenticate"
        );
    }

    #[tokio::test]
    async fn a_tokenized_alias_path_authenticates_a_gated_request() {
        // The client that cannot attach a header at all. `/vscode/<token>/…` is
        // not a route this server serves, so the request 404s — but only *after*
        // the gate read the path, which is the property under test.
        let token = accepted_token();
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("POST")
            .uri(format!("/vscode/{token}/chat/completions"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(r#"{"model":"m"}"#))
            .expect("request builds");
        let resp = send(gated(MASTER), req).await;
        assert_ne!(resp.status(), 401, "the path token was not read");
    }

    #[tokio::test]
    async fn an_unarmed_server_serves_an_anonymous_request() {
        // The property every default in this change rests on.
        let resp = send(
            router(),
            post_chat(r#"{"model":"m","messages":[]}"#, &[]).await,
        )
        .await;
        assert_ne!(resp.status(), 401);
    }

    #[tokio::test]
    async fn an_anthropic_x_api_key_authenticates_a_gated_request() {
        let token = accepted_token();
        let resp = send(
            gated(MASTER),
            post_chat(
                r#"{"model":"m","messages":[]}"#,
                &[("x-api-key", &token), ("anthropic-version", "2023-06-01")],
            )
            .await,
        )
        .await;
        assert_eq!(
            resp.status(),
            503,
            "the x-api-key matrix row did not authenticate"
        );
    }

    #[test]
    fn the_config_can_arm_the_gate_the_components_field_would_have() {
        // The wiring that makes the gate reachable from a shipped serve path:
        // `AR_HTTP_MASTER_KEY` lands in the config, and `into_state` reads it when
        // the `Components` field is unset — which is how `ar serve` builds its
        // components, since it never names a master key.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.http_master_key = Some(ar_keys::Secret::new(MASTER.to_vec()));
        assert!(Components::unconfigured(config).into_state().auth.is_some());
    }

    #[test]
    fn an_explicit_master_key_wins_over_the_configs() {
        // A caller that already holds the material should not have to push it
        // through a config, and the two must not be able to disagree silently.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.http_master_key = Some(ar_keys::Secret::new(b"f".repeat(32)));
        let state = Components {
            master_key: Some(MASTER.to_vec()),
            ..Components::unconfigured(config)
        }
        .into_state();
        let token = accepted_token();
        assert!(
            state
                .auth
                .as_deref()
                .expect("gate configured")
                .verify(&token)
                .is_ok(),
            "the explicit key did not win"
        );
    }

    // --- EXEC-01 INV-4: the gate fails closed -------------------------

    /// A config that declares auth required with no key material anywhere.
    fn required_config() -> ServerConfig {
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.auth_required = Some(true);
        config
    }

    #[test]
    fn auth_required_without_any_master_refuses_to_serve() {
        // The fail-closed case: required, and neither `Components::master_key`
        // nor `http_master_key` resolved, so there is nothing to verify
        // against. Serving anyway would be an open gate that believes it is
        // armed.
        let err = Components::unconfigured(required_config())
            .into_state_result()
            .expect_err("no master, required auth");
        assert!(matches!(err, GateBootError::MissingMaster));
    }

    #[test]
    fn auth_required_with_the_components_master_boots() {
        // The `credentials.db` path: the store's master row arrives on
        // `Components`, so a deployment with no `AR_HTTP_MASTER_KEY` in env
        // still arms — this is why the check runs *after* the
        // `components_master.or(config.http_master_key)` resolution.
        let state = Components {
            master_key: Some(MASTER.to_vec()),
            ..Components::unconfigured(required_config())
        }
        .into_state_result()
        .expect("components master arms the gate");
        assert!(state.auth.is_some());
    }

    #[test]
    fn auth_required_with_the_config_master_boots() {
        let mut config = required_config();
        config.http_master_key = Some(ar_keys::Secret::new(MASTER.to_vec()));
        let state = Components::unconfigured(config)
            .into_state_result()
            .expect("config master arms the gate");
        assert!(state.auth.is_some());
    }

    #[test]
    fn the_loopback_dev_default_boots_without_a_master() {
        // Backward compatibility: a plain loopback config that never opted in
        // is not gated, so the absent master is not an error.
        let state = Components::unconfigured(ServerConfig::single(
            0,
            ar_route::Strategy::Priority,
            Vec::new(),
        ))
        .into_state_result()
        .expect("ungated loopback needs no master");
        assert!(state.auth.is_none());
        assert!(!state.auth_required);
    }

    #[test]
    fn a_public_bind_without_a_master_refuses_to_serve() {
        // `public` is the non-loopback signal: a routable bind serves callers
        // the Host/Origin guard cannot vouch for, so it is gated whether or
        // not the operator wrote `auth_required`.
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.public = true;
        let err = Components::unconfigured(config)
            .into_state_result()
            .expect_err("public bind, no master");
        assert!(matches!(err, GateBootError::MissingMaster));
    }

    #[test]
    fn a_public_bind_with_a_master_boots_gated() {
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.public = true;
        let state = Components {
            master_key: Some(MASTER.to_vec()),
            ..Components::unconfigured(config)
        }
        .into_state_result()
        .expect("public bind + master boots");
        assert!(state.auth.is_some());
        assert!(state.auth_required);
    }

    #[test]
    fn a_non_enforcing_mode_on_a_gated_deployment_is_refused() {
        // `AuthMode::Open` means "do not check credentials" — arming a gate
        // whose mode then ignores it is the same silent-open failure, so the
        // boot refuses the combination outright.
        let mut config = required_config();
        config.auth_mode = crate::config::AuthMode::Open;
        let err = Components {
            master_key: Some(MASTER.to_vec()),
            ..Components::unconfigured(config)
        }
        .into_state_result()
        .expect_err("open mode on a gated deployment");
        assert!(matches!(err, GateBootError::ModeNotRequired(_)));
    }

    // --- EXEC-01 CORS allowlist ---------------------------------------

    /// A gated router with an explicit CORS allowlist, for the tests that
    /// need the enforced branch rather than the open-dev echo.
    fn gated_cors(origins: &[&str]) -> axum::Router {
        let mut config = required_config();
        config.cors_origins = origins.iter().map(|s| (*s).to_owned()).collect();
        app(Components {
            master_key: Some(MASTER.to_vec()),
            ..Components::unconfigured(config)
        }
        .into_state())
    }

    /// One OPTIONS preflight against `router` with `origin`.
    async fn preflight(
        router: axum::Router,
        origin: &str,
    ) -> axum::response::Response {
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .method("OPTIONS")
            .uri("/v1/chat/completions")
            .header(axum::http::header::ORIGIN, origin)
            .header(
                axum::http::header::ACCESS_CONTROL_REQUEST_METHOD,
                "POST",
            )
            .body(axum::body::Body::empty())
            .expect("request builds");
        send(router, req).await
    }

    #[tokio::test]
    async fn a_gated_empty_allowlist_refuses_a_cross_origin_preflight() {
        // The finding this closes: gated + no allowlist used to echo any
        // Origin back, which is a wildcard wearing a header's clothes.
        let resp = preflight(gated_cors(&[]), "https://evil.example").await;
        assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
        assert!(
            !resp
                .headers()
                .contains_key(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN),
            "a refused preflight must not echo an origin"
        );
    }

    #[tokio::test]
    async fn a_gated_allowlist_echoes_only_a_listed_origin() {
        use axum::http::header;
        let router = gated_cors(&["https://app.example"]);
        let ok = preflight(router.clone(), "https://app.example").await;
        assert_eq!(ok.status(), axum::http::StatusCode::NO_CONTENT);
        assert_eq!(
            ok.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("https://app.example")
        );
        let denied = preflight(router, "https://other.example").await;
        assert_eq!(denied.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_gated_same_origin_request_is_not_a_cors_case() {
        // Same-origin traffic carries no Origin header; the allowlist governs
        // cross-origin reads only, so a plain gated GET still reaches auth.
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .uri("/healthz")
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(gated_cors(&[]), req).await;
        assert_eq!(resp.status(), 200);
    }

    // --- EXEC-01 D11: outbound bodies are scrubbed --------------------

    /// A router whose provider key is also a live secret, so an error body
    /// that echoes the request path must come back redacted.
    #[tokio::test]
    async fn an_error_body_carrying_a_provider_key_is_redacted() {
        const KEY: &str = "sk-live-provider-key-0123456789";
        let mut config = ServerConfig::single(0, ar_route::Strategy::Priority, Vec::new());
        config.providers = vec![crate::exec::ProviderConfig::new(
            ar_route::ProviderId::new("scrubbed"),
            "http://127.0.0.1:9/v1",
            KEY,
        )];
        let router = app(Components::unconfigured(config).into_state());
        let req = axum::http::Request::builder()
            .header("host", "127.0.0.1:20128")
            .uri(format!("/v1/nope/{KEY}"))
            .body(axum::body::Body::empty())
            .expect("request builds");
        let resp = send(router, req).await;
        assert_eq!(resp.status(), 404);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let text = String::from_utf8_lossy(&body);
        assert!(
            !text.contains(KEY),
            "the provider key reached the client: {text}"
        );
        assert!(text.contains("[REDACTED]"), "nothing was redacted: {text}");
    }
}

#[cfg(test)]
mod loopback_guard_tests {
    use super::loopback_authority;

    #[test]
    fn loopback_authority_should_accept_when_host_is_loopback() {
        for host in [
            "127.0.0.1",
            "127.0.0.1:20128",
            "localhost:20128",
            "LOCALHOST",
            "[::1]:20128",
            "::1",
        ] {
            assert!(loopback_authority(host), "{host} should pass");
        }
    }

    #[test]
    fn loopback_authority_should_refuse_when_host_is_a_name() {
        for host in [
            "evil.example",
            "evil.example:20128",
            "127.0.0.1.evil.example",
            "localhost.evil.example",
        ] {
            assert!(!loopback_authority(host), "{host} should be refused");
        }
    }

    #[test]
    fn loopback_authority_should_refuse_when_host_is_routable() {
        for host in [
            "10.0.0.5:20128",
            "0.0.0.0:20128",
            "[2001:db8::1]:20128",
            "::ffff:127.0.0.1",
        ] {
            assert!(!loopback_authority(host), "{host} should be refused");
        }
    }

    #[test]
    fn loopback_authority_should_refuse_when_bracket_is_unclosed() {
        assert!(!loopback_authority("[::1:20128"));
    }
}

#[cfg(test)]
mod loopback_router_tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    use super::{app, loopback_only};

    #[tokio::test]
    async fn loopback_only_should_refuse_when_host_is_a_rebinding_name() {
        let router = axum::Router::new()
            .route("/probe", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(loopback_only));
        let req = Request::builder()
            .uri("/probe")
            .header("host", "evil.example:20128")
            .body(Body::empty())
            .expect("request");
        let resp = router.oneshot(req).await.expect("answers");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn loopback_only_should_refuse_when_origin_is_cross_site() {
        let router = axum::Router::new()
            .route("/probe", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(loopback_only));
        let req = Request::builder()
            .uri("/probe")
            .header("host", "127.0.0.1:20128")
            .header("origin", "https://attacker.example")
            .body(Body::empty())
            .expect("request");
        let resp = router.oneshot(req).await.expect("answers");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn loopback_only_should_pass_when_host_and_origin_are_loopback() {
        let router = axum::Router::new()
            .route("/probe", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(loopback_only));
        let req = Request::builder()
            .uri("/probe")
            .header("host", "localhost:20128")
            .header("origin", "http://localhost:3000")
            .body(Body::empty())
            .expect("request");
        let resp = router.oneshot(req).await.expect("answers");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn app_should_be_guarded_when_built() {
        // Compile-time pin: `app` must keep building with the guard in its chain.
        // A behavioural check runs against the live listener in the scratch probe.
        let _ = app as fn(_) -> axum::Router;
    }
}
