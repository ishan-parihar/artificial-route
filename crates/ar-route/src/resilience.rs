//! The single resilience layer: per-key exponential backoff with 429
//! `Retry-After` honoured, plus the two narrower scopes a per-key table cannot
//! express — `provider:model` lockout and a per-provider circuit breaker.
//!
//! Ported from `../OmniRoute/open-sse/services/chatCore/connectionCooldown.ts`
//! (the backoff), `open-sse/services/accountFallback.ts` (lockout, escalation
//! window, credits-vs-terminal signals) and `src/shared/utils/circuitBreaker.ts`
//! (state machine, per-class thresholds, half-open probe budget, open-cycle
//! backoff escalation). `open-sse/config/constants.ts` supplies the threshold
//! numbers.
//!
//! A per-key table alone cooled too much: one 404 on one model took the whole
//! provider out for the length of the window, so its healthy sibling models
//! were skipped too. Three scopes now, each answering one question, each with
//! its own gate:
//!
//! | scope | keyed on | tripped by | gate |
//! |---|---|---|---|
//! | key cooldown | credential | 408/5xx/transport/429 | [`Resilience::is_cooling`] |
//! | model lockout | `provider`+`model` | 429, quota bodies, retired models | [`Resilience::is_cooling_for`] |
//! | provider breaker | provider | repeated non-throttle failures | [`Resilience::is_usable`] |
//!
//! `docs/02-port-from-omniroute.md` shipped **one** layer on purpose. The other
//! two answer questions the first one cannot: *is this model* the problem, and
//! *is this provider* down at all.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::contract::Strng;

/// Base cooldown for the first failure. Matches the upstream API-key value (3s);
/// OAuth's 5s base is P5, when browser-session providers exist.
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(3);

/// Ceiling on the exponential growth.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(300);

/// Base cooldown for a model's first lockout. Upstream's
/// `modelLockoutSettings.baseCooldownMs`.
pub const LOCKOUT_BASE_COOLDOWN: Duration = Duration::from_secs(120);

/// Ceiling on model-lockout backoff. Upstream's `maxCooldownMs`.
pub const LOCKOUT_MAX_COOLDOWN: Duration = Duration::from_secs(1800);

/// Doublings before the lockout curve stops. Upstream's `maxBackoffSteps`.
pub const LOCKOUT_MAX_BACKOFF_STEPS: u32 = 10;

/// How long after one failure a *new* failure still counts as consecutive.
///
/// Upstream's `getFailureWindowMs` default. The load-bearing part is that the
/// window is measured from the last failure and then **extended by the cooldown
/// that failure applied** — see [`Resilience::lock_model`].
pub const LOCKOUT_ESCALATION_WINDOW: Duration = Duration::from_secs(1800);

/// Ceiling on a quota-exhaustion lockout.
///
/// Upstream clamps `getMsUntilTomorrow()` against the profile's
/// `maxCooldownMs`. We allow a full day, because a daily quota genuinely does
/// only clear at a day boundary — but the clamp still earns its place, because
/// the *escalation* on a repeat failure will happily ask for more.
pub const QUOTA_COOLDOWN_CAP: Duration = Duration::from_secs(24 * 60 * 60);

/// Completed `Open → probe → Open` cycles after which the breaker's reset
/// window doubles again, up to `1 << BREAKER_BACKOFF_STEPS` (16×). Upstream's
/// `maxBackoffMultiplier` default.
pub const BREAKER_BACKOFF_STEPS: u32 = 4;

/// How close to a model lock's expiry a half-open probe may be admitted,
/// capped. The lead is `min(applied / 2, this)` — a 300s lock probes during
/// its last 120s (up to 40% recovery-time savings when upstream heals early),
/// while a 20s lock probes during its last 10s. Proportional rather than
/// fixed so short locks are not probed before they have mostly run.
const MODEL_LOCK_PROBE_LEAD: Duration = Duration::from_secs(120);

/// Minimum spacing between half-open probes admitted on one model lock.
///
/// The probe budget is one per interval, mirroring the breaker's single-probe
/// budget: a burst of concurrent callers must not all re-test a still-dead
/// model at once. An interval rather than "once per lock" because a probe
/// that fails re-locks the model — the *next* lock gets its own window — and
/// a probe abandoned mid-flight (client disconnect) must not silence the
/// lock for the rest of its window.
const MODEL_LOCK_PROBE_INTERVAL: Duration = Duration::from_secs(60);

/// One key's error state.
#[derive(Clone, Copy, Debug)]
struct Cooldown {
    /// When the key becomes usable again.
    until: Instant,
    /// Consecutive failures. Reset to 0 on any success.
    failures: u32,
}

/// One `provider:model` lockout.
#[derive(Clone, Copy, Debug)]
struct ModelLock {
    /// When the lockout expires.
    until: Instant,
    /// Consecutive failures inside the escalation window, 1-based.
    failures: u32,
    /// When the failure that applied this lock landed.
    last_failure: Instant,
    /// The cooldown that failure applied, so the escalation window can be
    /// measured past it.
    applied: Duration,
    /// When the last half-open probe was admitted, if one was. Mirrors the
    /// breaker's `probe_spent_at`: the probe budget is one per
    /// [`MODEL_LOCK_PROBE_INTERVAL`], and a probe with no verdict does not
    /// permanently close the window — the next interval re-arms it.
    probe_at: Option<Instant>,
}

impl ModelLock {
    /// Whether this lock is still in force.
    fn cooling(&self, now: Instant) -> bool {
        now < self.until
    }

    /// Whether its last failure still counts towards escalation.
    ///
    /// The window is measured from the **last failure** and extended by the
    /// cooldown that failure applied (`now - last_failure <= window +
    /// applied`) — upstream's `now - lastFailureAt <= resetAfterMs +
    /// lastCooldownMs`. A lock that has expired but whose last failure is still
    /// inside that window has to survive the sweep: it is the only thing that
    /// carries `failures` forward, and the next refailure is precisely what
    /// arrives after expiry.
    fn escalates(&self, now: Instant, window: Duration) -> bool {
        now.saturating_duration_since(self.last_failure) <= window.saturating_add(self.applied)
    }

    /// Whether the entry has nothing left to say: neither cooling nor
    /// escalating. Only these are swept.
    fn spent(&self, now: Instant, window: Duration) -> bool {
        !self.cooling(now) && !self.escalates(now, window)
    }

    /// Whether this lock is inside its half-open probe window *and* the
    /// probe budget is unspent.
    ///
    /// The window is the last `min(applied / 2, MODEL_LOCK_PROBE_LEAD)` of
    /// the lock: early enough to matter on the 300s locks a throttle earns,
    /// late enough that a lock which is still genuinely running is not
    /// re-tested. The budget is one probe per `MODEL_LOCK_PROBE_INTERVAL`,
    /// so a burst of concurrent callers cannot all spend it — the first
    /// through the gate wins and the rest skip exactly as before.
    fn probe_admissible(&self, now: Instant, lead: Duration, interval: Duration) -> bool {
        if !self.cooling(now) {
            return false;
        }
        let remaining = self.until.saturating_duration_since(now);
        let lead = (self.applied / 2).min(lead);
        if remaining > lead {
            return false;
        }
        self.probe_at
            .is_none_or(|t| now.saturating_duration_since(t) >= interval)
    }
}

impl Cooldown {
    /// Whether its failure still counts, so a key's streak survives past the
    /// instant its cooldown expires. Same rule as [`ModelLock::escalates`];
    /// the key table records no per-failure `applied`, so the window alone
    /// bounds it.
    fn escalates(&self, now: Instant, window: Duration) -> bool {
        now.saturating_duration_since(self.until) <= window
    }
}

/// One provider's breaker.
#[derive(Clone, Copy, Debug)]
struct Breaker {
    state: BreakerState,
    class: BreakerClass,
    /// Consecutive failures. Mirrors the key table's count.
    failures: u32,
    /// When the current `Open` window started.
    opened_at: Instant,
    /// Completed `Open` cycles; each one lengthens the window.
    open_cycles: u32,
    /// Half-open probes still unspent.
    probes: u8,
    /// When the outstanding probe was spent, if one was.
    ///
    /// A probe is spent by `is_usable`, which is about to hand the target to a
    /// dispatch. Not every dispatch records a verdict on the breaker: a 429
    /// charges the model lockout, a 402 charges the pool, a client that hangs
    /// up settles the stream, and the routing filter that builds the chain
    /// used to spend one for a request it never made. Without this stamp the
    /// table cannot tell "spent a moment ago" from "spent and abandoned", and
    /// an abandoned probe would keep the provider out of rotation for the life
    /// of the process, since half-open has no exit but a verdict. `refresh`
    /// re-arms the probe one window after this stamp, which is what bounds the
    /// damage to one window.
    probe_spent_at: Option<Instant>,
}

/// Single-probe budget. Upstream's `halfOpenRequests: 1`.
const HALF_OPEN_PROBES: u8 = 1;

/// What the two narrower scopes own.
///
/// One mutex because retiring a provider and locking one of its models must not
/// interleave: a caller that retires and then locks the same `provider:model`
/// would otherwise be able to leave a lockout behind a retirement.
#[derive(Debug, Default)]
struct Scopes {
    locks: HashMap<Strng, ModelLock>,
    retired_models: HashSet<Strng>,
    retired_providers: HashSet<Strng>,
}

/// Why a model is locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockReason {
    /// A throttle or a refusal that clears on its own: exponential lockout on
    /// this model alone, leaving the provider's other models serving.
    Throttled,
    /// The account's *allowance* is spent. A backoff step is the wrong unit —
    /// a quota-exhausted provider re-selected every few seconds until the money
    /// arrives is exactly the failure mode a long lockout removes.
    QuotaExhausted,
    /// One model's transient failure: a 5xx, a stall, a transport drop, or an
    /// empty 2xx. Exponential lockout on this model alone; the provider's
    /// breaker counts the same failure endpoint-wide (docs/22, D1).
    Unavailable,
    /// Nothing recovers on a timer. The model (or the account) is retired, not
    /// cooled: no cooldown is long enough, so any of them is just latency.
    Terminal,
}

/// Which provider profile a breaker runs on.
///
/// Upstream's `PROVIDER_PROFILES` `circuitBreakerThreshold` /
/// `circuitBreakerReset` pair (`constants.ts`): an OAuth session recovers more
/// slowly than an API key, so it gets fewer attempts and a longer reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BreakerClass {
    /// 8 failures, 60s reset.
    OAuth,
    /// 12 failures, 30s reset. The default: the router cannot see a
    /// provider's credential type, and an API key is the common case.
    #[default]
    Key,
}

impl BreakerClass {
    /// Consecutive failures before the breaker opens.
    #[must_use]
    pub const fn threshold(self) -> u32 {
        match self {
            Self::OAuth => 8,
            Self::Key => 12,
        }
    }

    /// How long the breaker stays open before it admits one probe.
    #[must_use]
    pub const fn reset(self) -> Duration {
        match self {
            Self::OAuth => Duration::from_secs(60),
            Self::Key => Duration::from_secs(30),
        }
    }
}

/// Breaker state.
///
/// Named `BreakerState` rather than `CircuitState` because `crate::auto`
/// already exports a `CircuitState` for the auto-combo health factor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BreakerState {
    /// Dispatching normally.
    #[default]
    Closed,
    /// Short-circuiting; the caller reroutes.
    Open,
    /// Admitting exactly one probe.
    HalfOpen,
}

/// Per-key cooldown table, plus the two narrower scopes.
///
/// The key table is the layer routing needs; the lockout and breaker tables are
/// the ones that stop it cooling too much. See the module docs for the split.
#[derive(Debug)]
pub struct Resilience {
    state: Mutex<HashMap<Strng, Cooldown>>,
    base: Duration,
    max: Duration,
    scopes: Mutex<Scopes>,
    breakers: Mutex<HashMap<Strng, Breaker>>,
    /// Test-only override of [`BreakerClass::reset`], so the state machine can
    /// be exercised without a 30s sleep.
    reset_override: Option<Duration>,
    /// Test-only override of [`LOCKOUT_ESCALATION_WINDOW`], same reason. The
    /// lockout *base* needs no knob: it arrives per call.
    lock_window: Duration,
    /// Half-open probe lead for model locks — `min(applied / 2, this)`.
    /// A field rather than a bare constant so tests can shrink it; production
    /// always carries [`MODEL_LOCK_PROBE_LEAD`].
    probe_lead: Duration,
    /// Minimum spacing between probes on one model lock.
    probe_interval: Duration,
    /// Providers holding more than one credential, marked once at boot. The
    /// cooldowns this table charges are endpoint- and model-scoped; a
    /// one-credential fault on a marked provider belongs to the executor's
    /// per-key state instead, so the failure-scope charges consult this set
    /// before cooling a provider every healthy sibling shares.
    multi: Mutex<HashSet<Strng>>,
    /// Consecutive 429s seen on a multi-credential `provider:model`.
    ///
    /// A multi-credential provider fails one credential at a time, so a
    /// single 429 says nothing about the model: it may be one key among
    /// seven. This counts them so the model can be charged once the
    /// provider's whole pool has refused, which is the point at which "this
    /// key is throttled" stops being the explanation and "this model is
    /// throttled" starts.
    ///
    /// Keyed by `provider:model` through `model_key`, so two combos that
    /// share one target share one count — which is the point: the pool is
    /// shared whether or not the combos are.
    strikes: Mutex<HashMap<Strng, u32>>,
    /// Credentials per multi-credential provider, as declared at boot.
    ///
    /// The value [`Resilience::mark_multi`] was seeded with. Stored rather
    /// than implied by membership of `multi`, because it is the strike
    /// threshold and a provider with 2 keys and one with 7 both need to be
    /// distinguishable.
    key_counts: Mutex<HashMap<Strng, u32>>,
    /// Shared billing pool each provider draws its allowance from.
    ///
    /// Defaults to the provider's own id, so a provider that is the only
    /// consumer of its credential scopes exactly as it always did. An entry
    /// here says "these provider ids are one account", which is what makes a
    /// quota lockout recorded against one of them land on all of them.
    ///
    /// The reason this table exists at all: the live config points
    /// `experiential-labs`, `exp-alpha` and `exp-beta` at one
    /// credential and one 1M-tokens/day pool. The router's quota table is
    /// keyed by `provider:model`, so exhausting the pool through one alias
    /// left the other two aliases open and burning — the recorded
    /// 1,428,993-tokens-on-2026-11-26 overrun. Pool identity is the only fact
    /// that names the account rather than the route to it.
    ///
    /// Populated once at boot from the config, never at request time: which
    /// providers share a credential is a static property of the config file,
    /// and re-deriving it per request would make the answer depend on the
    /// order targets are resolved in.
    pools: Mutex<HashMap<Strng, Strng>>,
    /// The dispatch base URL each provider id resolves to.
    ///
    /// The attempt loop knows a target's provider id but not the URL the
    /// executor will POST to, and `custom_providers` nodes are named nothing
    /// the quirks table carries — yet they still talk to a known host
    /// (`nvidia-alt` → `integrate.api.nvidia.com`). This map is how
    /// [`quota_boundary_for_target`] inherits a known boundary for them.
    ///
    /// Seeded from `ar-server`'s provider table on each resolve: provider
    /// rows can change under a hot-reloaded config, so the map is refreshed
    /// rather than frozen at boot, and an identical re-write is a no-op.
    dispatch_urls: Mutex<HashMap<Strng, Strng>>,
    /// Append-only file every retirement is written to, when armed.
    ///
    /// Retirement is otherwise process-local: a 410'd model is re-discovered
    /// dead once per boot, on every host, forever. The log makes the verdict
    /// durable — replayed by [`Resilience::with_retirement_log`] — so a
    /// restart does not buy one wasted upstream call per retired leg. Arming
    /// is opt-in because the file is operator state, not router state: a
    /// deployment that wants retirements to reset on restart simply does not
    /// name a path.
    retirement_log: Option<std::path::PathBuf>,
}

impl Resilience {
    /// Builds a table with the default 3s → 300s exponential schedule.
    #[must_use]
    pub fn new() -> Self {
        Self::with_backoff(DEFAULT_BASE_BACKOFF, DEFAULT_MAX_BACKOFF)
    }

    /// Builds a table with an explicit exponential schedule.
    ///
    /// The bounds are calibration knobs, not internal constants: upstream
    /// rate-limit windows differ per provider, and a deployment that needs a
    /// different curve should not have to edit this file.
    #[must_use]
    pub fn with_backoff(base: Duration, max: Duration) -> Self {
        Self {
            state: Mutex::new(HashMap::new()),
            base,
            max,
            scopes: Mutex::new(Scopes::default()),
            breakers: Mutex::new(HashMap::new()),
            reset_override: None,
            lock_window: LOCKOUT_ESCALATION_WINDOW,
            probe_lead: MODEL_LOCK_PROBE_LEAD,
            probe_interval: MODEL_LOCK_PROBE_INTERVAL,
            multi: Mutex::new(HashSet::new()),
            strikes: Mutex::new(HashMap::new()),
            key_counts: Mutex::new(HashMap::new()),
            pools: Mutex::new(HashMap::new()),
            dispatch_urls: Mutex::new(HashMap::new()),
            retirement_log: None,
        }
    }

    /// Arms the durable retirement log at `path` and replays what it holds.
    ///
    /// Lines are `m<TAB>provider<TAB>model` and `p<TAB>provider`; anything
    /// else is ignored, so the file survives being hand-edited. A missing or
    /// unreadable file simply starts empty — persistence is a convenience,
    /// never a boot dependency. Returns `self` so it chains off [`Self::new`].
    #[must_use]
    pub fn with_retirement_log(mut self, path: std::path::PathBuf) -> Self {
        if let Ok(contents) = std::fs::read_to_string(&path)
            && let Ok(mut scopes) = self.scopes.lock()
        {
            for line in contents.lines() {
                let mut fields = line.split('\t');
                match (fields.next(), fields.next(), fields.next()) {
                    (Some("m"), Some(provider), Some(model)) => {
                        scopes
                            .retired_models
                            .insert(model_key(provider, model));
                    }
                    (Some("p"), Some(provider), None) => {
                        scopes.retired_providers.insert(Strng::from(provider));
                    }
                    _ => {}
                }
            }
        }
        self.retirement_log = Some(path);
        self
    }

    /// Appends one retirement line. Best-effort: a full disk must not turn a
    /// routing verdict into a panic, and the in-memory state is already
    /// correct — the log only has to be right for the *next* boot.
    fn log_retirement(&self, line: &str) {
        let Some(path) = &self.retirement_log else {
            return;
        };
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            && writeln!(file, "{line}").is_err()
        {
            tracing::warn!("retirement log write failed");
        }
    }

    /// Marks `provider` as holding more than one credential, and records how
    /// many.
    ///
    /// Called once at boot from the executor registry: a provider row with a
    /// keyless or single-key `api_keys` stays unmarked and keeps the P0
    /// semantics untouched.
    ///
    /// `keys` is the strike threshold, so it is stored rather than re-derived:
    /// a provider with 2 credentials and one with 7 must tolerate a different
    /// number of simultaneous key-level refusals before the model is charged.
    pub fn mark_multi(&self, provider: &str, keys: u32) {
        let id = Strng::from(provider);
        self.multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.clone());
        self.key_counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, keys.max(1));
    }

    /// Whether `provider` dispatches under more than one credential.
    #[must_use]
    pub fn is_multi(&self, provider: &str) -> bool {
        self.multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&Strng::from(provider))
    }

    /// Records that `providers` all draw from one shared billing pool.
    ///
    /// A pool is named by its first member, so the id an operator reads in a
    /// log line or a metric label is a real provider id rather than a
    /// synthesised label nothing else knows. Every member — including the
    /// first — is stored explicitly, so "which pool is this provider in" is
    /// one lookup with no special case for the naming member.
    ///
    /// One member is a no-op rather than an identity: a pool of one is just
    /// the provider, which is what the absent-entry default already means.
    /// Storing it would make [`Resilience::pool_of`] answer a question with a
    /// name that implies sharing where there is none.
    ///
    /// Called once at boot from the config reader, which is the only place
    /// that knows which credential each provider resolves to.
    pub fn mark_pool(&self, providers: &[&str]) {
        let Some((first, rest)) = providers.split_first() else {
            return;
        };
        if rest.is_empty() {
            return;
        }
        let pool = Strng::from(*first);
        if let Ok(mut pools) = self.pools.lock() {
            for provider in providers {
                pools.insert(Strng::from(*provider), pool.clone());
            }
        }
    }

    /// Records the base URL `provider` dispatches to.
    ///
    /// Idempotent: re-writing the same pair costs one lock and no allocation
    /// of consequence, which is what lets the request path refresh the map
    /// against a hot-reloaded config without a "seeded" flag that would go
    /// stale the moment a `custom_providers` row is added.
    pub fn mark_dispatch_url(&self, provider: &str, base_url: &str) {
        if base_url.is_empty() {
            return;
        }
        let mut urls = self
            .dispatch_urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = Strng::from(provider);
        if urls.get(&id).is_some_and(|u| u.as_ref() == base_url) {
            return;
        }
        urls.insert(id, Strng::from(base_url));
    }

    /// The base URL last recorded for `provider`, if any.
    #[must_use]
    pub(crate) fn dispatch_url_for(&self, provider: &str) -> Option<Strng> {
        self.dispatch_urls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(provider)
            .cloned()
    }

    /// The shared billing pool `provider` draws from: its own id when it
    /// shares none.
    ///
    /// Never fails, never blocks on I/O: an unknown provider is its own pool,
    /// which is the correct conservative answer for a provider nothing has
    /// claimed shares a credential with anything.
    #[must_use]
    pub fn pool_of(&self, provider: &str) -> Strng {
        self.pools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(provider)
            .cloned()
            .unwrap_or_else(|| Strng::from(provider))
    }

    /// Every provider sharing `provider`'s billing pool, including itself.
    ///
    /// This is what a pool-scoped charge walks: exhausting a shared allowance
    /// through one alias has to cool every alias that reads from it, or the
    /// router keeps serving from the two that happen not to have been the one
    /// that got refused.
    ///
    /// The naming member is **not** special-cased. A pool is named after one of
    /// its own members by construction, so "the pool is this provider" reads
    /// identically whether the provider is the naming member or one nothing
    /// grouped — an early return on that condition silently reported a pool of
    /// one for the naming member, which is exactly the alias most likely to be
    /// dispatched first.
    #[must_use]
    pub fn pool_members(&self, provider: &str) -> Vec<Strng> {
        let pool = self.pool_of(provider);
        let mut members: Vec<Strng> = self
            .pools
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, p)| p.as_ref() == pool.as_ref())
            .map(|(id, _)| id.clone())
            .collect();
        // A provider nothing grouped is not in the table at all, and its own
        // row is still the whole answer: the caller always gets itself back,
        // so a pool-scoped walk never skips the provider it was called for.
        if members.is_empty() {
            members.push(Strng::from(provider));
        }
        members
    }

    /// Counts one 429 on a multi-credential `provider:model`, and says whether
    /// the model itself should now be locked.
    ///
    /// The whole answer to the multi-credential blind spot. A provider whose
    /// pool refuses one key at a time publishes nothing a model-scoped table
    /// can act on, so `provider:model` accumulated no state at all and the next
    /// request walked straight back into the same target — which is how a
    /// shared hot spot served 429s to a router that had recorded nothing.
    ///
    /// `true` once the strikes reach the provider's own key count: at that
    /// point every credential has refused and "one key is throttled" is no
    /// longer an available explanation. `Retry-After` present means the
    /// upstream has already scoped the refusal itself, so it forces `true` on
    /// the first refusal rather than waiting for the pool to drain.
    ///
    /// A success clears the count — see [`Resilience::record_success`] — so a
    /// target that is merely intermittently throttled never reaches the
    /// threshold and never gets locked.
    #[must_use]
    pub fn note_multi_throttle(&self, provider: &str, model: &str) -> bool {
        let key = model_key(provider, model);
        let keys = self
            .key_counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&Strng::from(provider))
            .copied()
            .unwrap_or(1);
        let mut strikes = self
            .strikes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = strikes.get(&key).copied().unwrap_or(0).saturating_add(1);
        strikes.insert(key, next);
        next >= keys
    }

    /// Records a failure for `key` and returns the cooldown now in effect.
    ///
    /// `retry_after` (a parsed upstream `Retry-After`) wins when it is longer
    /// than our own schedule: the provider knows its own window and guessing
    /// shorter just earns a second 429. Grows the failure count either way, so
    /// a provider that keeps sending `Retry-After: 1` still escalates.
    ///
    /// One lock for the whole read-modify-write: a three-lock version lets two
    /// concurrent failures both read `failures: 0` and both schedule `base`.
    pub fn record_failure(&self, key: &str, retry_after: Option<Duration>) -> Duration {
        let Ok(mut state) = self.state.lock() else {
            tracing::warn!("resilience table poisoned, failure not recorded");
            return Duration::ZERO;
        };
        let now = Instant::now();
        let failures = state.get(key).map_or(0, |c| c.failures);
        let backoff = self.backoff_for(failures);
        let until = now + backoff.max(retry_after.unwrap_or(Duration::ZERO));
        state.insert(
            Strng::from(key),
            Cooldown {
                until,
                failures: failures.saturating_add(1),
            },
        );
        until.saturating_duration_since(now)
    }

    /// Clears all error state for `key`. A success wipes the failure count, so
    /// the next failure starts from `base` again.
    pub fn record_success(&self, key: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.remove(key);
        }
    }

    /// Clears the multi-credential strike count for one `provider:model`.
    ///
    /// A separate call from [`Resilience::record_success`] because that one is
    /// keyed by whatever the attempt loop charged — usually a bare provider id,
    /// which cannot name the model. The attempt loop knows the pair, so it is
    /// the one that calls this.
    ///
    /// Without it an intermittently-throttled target would accumulate strikes
    /// across minutes and eventually lock, which is the false positive this
    /// counter exists to avoid.
    pub fn clear_multi_strikes(&self, provider: &str, model: &str) {
        if let Ok(mut strikes) = self.strikes.lock() {
            strikes.remove(&model_key(provider, model));
        }
    }

    /// Remaining cooldown for `key`, or `None` when the key is usable now.
    ///
    /// Expired entries are swept here, so a caller that keeps asking never
    /// grows the table. This is the *key-only* view; the model-scoped gate is
    /// [`Resilience::is_cooling_for`].
    #[must_use]
    pub fn cooling(&self, key: &str) -> Option<Duration> {
        let mut state = self.state.lock().ok()?;
        let now = Instant::now();
        // Keep an entry whose cooldown has expired but whose failure is still
        // inside the window: it carries the streak the *next* failure needs.
        // Only a genuinely spent entry is swept.
        state.retain(|_, c| c.escalates(now, self.lock_window));
        let remaining = state.get(key)?.until.saturating_duration_since(now);
        (remaining > Duration::ZERO).then_some(remaining)
    }

    /// Whether `key` is currently in cooldown. The routing gate calls this
    /// before spending an attempt on a known-dead key.
    #[must_use]
    pub fn is_cooling(&self, key: &str) -> bool {
        self.cooling(key).is_some()
    }

    /// Consecutive failure count for `key`, 0 when healthy.
    #[must_use]
    pub fn failures(&self, key: &str) -> u32 {
        self.state
            .lock()
            .map_or(0, |s| s.get(key).map_or(0, |c| c.failures))
    }

    /// `base * 2^failures`, clamped to `max`.
    ///
    /// The shift is capped at 31 so `1u32 << failures` cannot overflow; at that
    /// point the product is already far past any realistic `max` and the clamp
    /// takes over.
    fn backoff_for(&self, failures: u32) -> Duration {
        let scaled = self.base.saturating_mul(1u32 << failures.min(31));
        scaled.min(self.max)
    }

    // ─── model lockout ───────────────────────────────────────────────

    /// Locks one `provider:model` for exactly `cooldown`, with no escalation.
    ///
    /// This is the upstream-reset path: when the provider states the window
    /// itself — a `Retry-After` header — that window is the answer, and
    /// doubling it on each consecutive refusal would invent a longer outage
    /// than the provider asked for. Upstream's `recordModelLockoutFailure`
    /// does the same: an `exactCooldownMs` from an authoritative reset is
    /// used as-is and never goes through `getScaledCooldown`.
    ///
    /// The failure count still advances, so the *next* refusal without an
    /// upstream hint resumes the ordinary escalation from where this left off
    /// rather than restarting at one.
    ///
    /// A lock already longer than the new one is preserved, matching
    /// [`Resilience::lock_model`].
    pub fn lock_model_exact(
        &self,
        provider: &str,
        model: &str,
        reason: LockReason,
        cooldown: Duration,
    ) -> Duration {
        if reason == LockReason::Terminal {
            self.retire_model(provider, model);
            return Duration::ZERO;
        }
        let Ok(mut scopes) = self.scopes.lock() else {
            tracing::warn!("resilience scopes poisoned, model not locked");
            return Duration::ZERO;
        };
        let now = Instant::now();
        scopes.locks.retain(|_, l| !l.spent(now, self.lock_window));
        let key = model_key(provider, model);
        let previous = scopes.locks.get(&key).copied();
        let failures = previous.map_or(1, |p| {
            let window = self.lock_window + p.applied;
            if now.saturating_duration_since(p.last_failure) <= window {
                p.failures.saturating_add(1)
            } else {
                1
            }
        });
        let until = now + cooldown;
        if let Some(p) = previous
            && p.until > until
        {
            return p.until.saturating_duration_since(now);
        }
        scopes.locks.insert(
            key,
            ModelLock {
                until,
                failures,
                last_failure: now,
                applied: cooldown,
                probe_at: None,
            },
        );
        cooldown
    }

    /// Locks one `provider:model` and returns the cooldown now in effect.
    ///
    /// `cooldown` is the *base* for this class, escalated per consecutive
    /// failure — `cooldown * 2^min(failures-1, LOCKOUT_MAX_BACKOFF_STEPS)`,
    /// clamped to `LOCKOUT_MAX_COOLDOWN` for a throttle and
    /// `QUOTA_COOLDOWN_CAP` for a spent allowance. One curve, two ceilings:
    /// the ceiling is per-reason because a throttle and a quota are not the
    /// same quantity, and a shared ceiling would cap the daily one back to
    /// 30 minutes.
    ///
    /// The escalation window is `LOCKOUT_ESCALATION_WINDOW` **plus the
    /// cooldown the previous failure applied**, so a model that fails again the
    /// instant its lockout expires keeps escalating instead of restarting at 1
    /// — upstream's `now - lastFailureAt <= resetAfterMs + lastCooldownMs`
    /// (`accountFallback.ts`). The `+ applied` half is not decoration: a lockout
    /// longer than the window would otherwise reset the count on every single
    /// re-failure, which is precisely the case the long cooldown creates.
    ///
    /// A lock already longer than the new one is preserved — `lockModel`'s
    /// `existing.until > newUntil` guard — so a caller offering a small
    /// cooldown cannot shorten a long one.
    pub fn lock_model(
        &self,
        provider: &str,
        model: &str,
        reason: LockReason,
        cooldown: Duration,
    ) -> Duration {
        if reason == LockReason::Terminal {
            self.retire_model(provider, model);
            return Duration::ZERO;
        }
        let Ok(mut scopes) = self.scopes.lock() else {
            tracing::warn!("resilience scopes poisoned, model not locked");
            return Duration::ZERO;
        };
        let now = Instant::now();
        scopes.locks.retain(|_, l| !l.spent(now, self.lock_window));
        let key = model_key(provider, model);
        let previous = scopes.locks.get(&key).copied();
        let failures = previous.map_or(1, |p| {
            let window = self.lock_window + p.applied;
            if now.saturating_duration_since(p.last_failure) <= window {
                p.failures.saturating_add(1)
            } else {
                1
            }
        });
        let max = match reason {
            LockReason::QuotaExhausted => QUOTA_COOLDOWN_CAP,
            // A transient refusal keeps the ceiling the provider-scope cooldown had
            // before it moved to the model (docs/22, D1): five minutes, not thirty.
            LockReason::Unavailable => DEFAULT_MAX_BACKOFF,
            _ => LOCKOUT_MAX_COOLDOWN,
        };
        let applied = cooldown
            .saturating_mul(1u32 << (failures - 1).min(LOCKOUT_MAX_BACKOFF_STEPS))
            .min(max);
        let until = now + applied;
        if let Some(p) = previous
            && p.until > until
        {
            return p.until.saturating_duration_since(now);
        }
        scopes.locks.insert(
            key,
            ModelLock {
                until,
                failures,
                last_failure: now,
                applied,
                probe_at: None,
            },
        );
        applied
    }

    /// Locks one `provider:model` for a *spent shared allowance* and returns
    /// the cooldown now in effect.
    ///
    /// A quota is the one fault whose real scope is neither the provider nor
    /// the model: it is the account, and several providers can be routes into
    /// one account. The live config points three experiential-labs aliases at
    /// a single credential with a single daily allowance, so a 402 on any one
    /// of them means all three are out. Locking only the one that happened to
    /// be asked is what let the router keep dispatching to the other two
    /// against a pool that was already empty.
    ///
    /// So this walks [`Resilience::pool_members`] and locks **each member's
    /// model of the same name** — not every model on every member. A shared
    /// quota is shared per model: `exp-alpha` runs one model, and locking
    /// `experiential-labs`'s *other* model would retire capacity nothing has
    /// measured. `exp-alpha`'s own model is the one that draws the same
    /// shared balance, so it is the one that gets locked.
    ///
    /// Callers pass the model as the *calling* provider spells it, which is
    /// the semantics `ComboTarget::model` already carries.
    ///
    /// The return is the longest cooldown any member took, which is the
    /// window a `Retry-After` should advertise: the pool is usable again only
    /// when its slowest member is.
    ///
    /// No escalation across members. Each member's own `provider:model` key
    /// escalates on its own failures exactly as [`Resilience::lock_model`]
    /// does; propagating one member's `failures` count into another's key
    /// would invent repeat failures a provider never saw, and the escalation
    /// curve is per-key by construction.
    pub fn lock_pool_models(
        &self,
        provider: &str,
        model: &str,
        reason: LockReason,
        cooldown: Duration,
    ) -> Duration {
        self.pool_members(provider)
            .iter()
            .map(|member| self.lock_model(member.as_ref(), model, reason, cooldown))
            .max()
            .unwrap_or(Duration::ZERO)
    }

    /// Remaining lockout for `provider:model`, or `None` when the model is
    /// usable now. A retired model is not "cooling" — it has no window left to
    /// report — so it reads `None` here and `true` on
    /// [`Resilience::is_cooling_for`].
    #[must_use]
    pub fn model_cooling(&self, provider: &str, model: &str) -> Option<Duration> {
        let mut scopes = self.scopes.lock().ok()?;
        let now = Instant::now();
        // Only a lock that is neither cooling nor escalating is swept. Sweeping
        // an expired-but-escalating lock is what used to reset `failures` to 1
        // on every single refailure.
        scopes.locks.retain(|_, l| !l.spent(now, self.lock_window));
        let remaining = scopes.locks.get(&model_key(provider, model))?.until;
        Some(remaining.saturating_duration_since(now)).filter(|d| *d > Duration::ZERO)
    }

    /// Whether `provider:model` is unusable: the key is cooling, the model is
    /// locked, either is retired, or **a provider that shares this one's
    /// billing pool has locked the same model**.
    ///
    /// The pool arm is what makes a shared allowance behave like one account.
    /// Without it, `lock_pool_models` records the exhaustion against every
    /// alias but this gate still answers per-alias — and the alias that happens
    /// not to have been the one that got 402'd looks perfectly healthy. The
    /// lock and the gate have to agree on scope, or the lock is decoration.
    ///
    /// Deliberately *not* reciprocal: this asks whether `provider:model` is
    /// unusable, so it checks whether any pool member locked *this model*, not
    /// whether any model on the pool is locked. A different model on a pool
    /// member is a different quota draw and stays routable.
    ///
    /// This is the lockout-aware sibling of [`Resilience::is_cooling`], and the
    /// gate a routing caller wants once it knows the model it intends to pick:
    /// a key whose other models are fine should not cost this one its turn.
    #[must_use]
    pub fn is_cooling_for(&self, provider: &str, model: &str) -> bool {
        if self.is_cooling(provider) || self.model_cooling(provider, model).is_some() {
            return true;
        }
        if self.is_retired_model(provider, model) {
            return true;
        }
        self.pool_members(provider).iter().any(|member| {
            member.as_ref() != provider && self.model_cooling(member, model).is_some()
        })
    }

    /// Shared half-open admissibility for `provider:model`, evaluated under
    /// one `scopes` lock so the check-and-spend is atomic.
    ///
    /// Returns the lock's key when a probe may be admitted: the model's own
    /// lock must be cooling inside its probe window with budget unspent, the
    /// provider key must not be cooling, the model must not be retired, and
    /// no pool member may hold a *non-probeable* lock on the same model —
    /// a member still inside its window means the shared allowance is
    /// genuinely spoken for and this alias's probe would only re-confirm it.
    fn probe_lock(
        &self,
        scopes: &Scopes,
        provider: &str,
        model: &str,
        members: &[Strng],
        now: Instant,
    ) -> Option<Strng> {
        let key = model_key(provider, model);
        let lock = scopes.locks.get(&key)?;
        if !lock.probe_admissible(now, self.probe_lead, self.probe_interval) {
            return None;
        }
        let member_blocked = members
            .iter()
            .filter(|m| m.as_ref() != provider)
            .any(|m| {
                let Some(l) = scopes.locks.get(&model_key(m.as_ref(), model)) else {
                    return false;
                };
                l.cooling(now)
                    && !l.probe_admissible(now, self.probe_lead, self.probe_interval)
            });
        (!member_blocked && !scopes.retired_models.contains(&key)).then_some(key)
    }

    /// Whether `provider:model`'s lock is inside its half-open probe window.
    ///
    /// The read-only twin of [`Resilience::spend_model_probe`], for the same
    /// reason [`Resilience::breaker_state`] exists beside `is_usable`: the
    /// routing filter runs once per candidate on every request and must not
    /// spend the probe budget — the attempt loop's dispatch gate is the one
    /// that charges it.
    #[must_use]
    pub fn model_lock_probe_open(&self, provider: &str, model: &str) -> bool {
        if self.is_cooling(provider) || self.is_retired_model(provider, model) {
            return false;
        }
        let members = self.pool_members(provider);
        let Ok(mut scopes) = self.scopes.lock() else {
            return false;
        };
        let now = Instant::now();
        scopes.locks.retain(|_, l| !l.spent(now, self.lock_window));
        self.probe_lock(&scopes, provider, model, &members, now)
            .is_some()
    }

    /// Admits one half-open probe for `provider:model`, atomically.
    ///
    /// Returns `true` when the caller may dispatch despite
    /// [`Resilience::is_cooling_for`] answering `true`: the model's lock is
    /// inside its probe window, the budget is unspent, and no other
    /// `is_cooling_for` arm (cooling key, retired model, blocked pool member)
    /// independently forbids the dispatch. The probe is charged here —
    /// `probe_at` is stamped before the caller dispatches — so a burst of
    /// concurrent requests admits exactly one.
    ///
    /// A probe that succeeds should be followed by
    /// [`Resilience::clear_model_lock`]; a probe that fails re-locks through
    /// the ordinary `lock_model` path and escalates like any other failure.
    #[must_use]
    pub fn spend_model_probe(&self, provider: &str, model: &str) -> bool {
        if self.is_cooling(provider) || self.is_retired_model(provider, model) {
            return false;
        }
        let members = self.pool_members(provider);
        let Ok(mut scopes) = self.scopes.lock() else {
            return false;
        };
        let now = Instant::now();
        scopes.locks.retain(|_, l| !l.spent(now, self.lock_window));
        let Some(key) = self.probe_lock(&scopes, provider, model, &members, now) else {
            return false;
        };
        if let Some(lock) = scopes.locks.get_mut(&key) {
            lock.probe_at = Some(now);
        }
        true
    }

    /// Clears `provider:model`'s lockout outright.
    ///
    /// Called when a half-open probe succeeds: the model answered, so the
    /// lockout's reason is gone and waiting out the remainder of the window
    /// would only delay recovery the probe just proved. The failure streak
    /// goes with the entry — a recovered model's next failure starts the
    /// escalation curve over, which is the same accounting a provider
    /// breaker's close performs.
    pub fn clear_model_lock(&self, provider: &str, model: &str) {
        if let Ok(mut scopes) = self.scopes.lock() {
            scopes.locks.remove(&model_key(provider, model));
        }
    }

    /// Retires `provider:model` outright.
    ///
    /// Upstream's `MODEL_PERMANENTLY_UNAVAILABLE_PATTERNS`: a retired model
    /// 404s/410s on *every* future request, so a cooldown — however long — just
    /// buys one wasted upstream call per window, and at volume that reads as
    /// abuse. With no retirement log armed, retirement is undone by a restart;
    /// with one, the verdict survives it (see [`Self::with_retirement_log`]).
    pub fn retire_model(&self, provider: &str, model: &str) {
        if let Ok(mut scopes) = self.scopes.lock() {
            let key = model_key(provider, model);
            scopes.locks.remove(&key);
            scopes.retired_models.insert(key);
        }
        self.log_retirement(&format!("m\t{provider}\t{model}"));
    }

    /// Retires the whole provider: a deactivated, disabled or suspended
    /// account. The credential behind the key is gone, so there is nothing left
    /// for the other models to fall back to.
    pub fn retire_provider(&self, provider: &str) {
        if let Ok(mut scopes) = self.scopes.lock() {
            scopes.retired_providers.insert(Strng::from(provider));
        }
        self.log_retirement(&format!("p\t{provider}"));
    }

    /// Whether `provider:model` has been retired.
    #[must_use]
    pub fn is_retired_model(&self, provider: &str, model: &str) -> bool {
        self.scopes
            .lock()
            .is_ok_and(|s| s.retired_models.contains(&model_key(provider, model)))
    }

    /// Whether `provider` has been retired.
    #[must_use]
    pub fn is_retired_provider(&self, provider: &str) -> bool {
        self.scopes
            .lock()
            .is_ok_and(|s| s.retired_providers.contains(provider))
    }

    // ─── provider breaker ────────────────────────────────────────────

    /// Whether a request to `provider` may be dispatched *now*.
    ///
    /// This is the pre-dispatch seam: `!resilience.is_usable(p.as_str())`
    /// beside `resilience.is_cooling_for(p, model)` in the candidate filter
    /// `strategy.rs`'s `pick_filtered` already takes. Wiring it there is the
    /// caller's edit, not this file's.
    ///
    /// **It spends a probe.** In `HalfOpen` this decrements the single-probe
    /// budget, exactly like upstream's `execute()` gate: a check that did not
    /// charge would let a burst of concurrent callers all probe at once, which
    /// is the thundering herd the budget exists to prevent. Read the state
    /// without spending with [`Resilience::breaker_state`].
    #[must_use]
    pub fn is_usable(&self, provider: &str) -> bool {
        if self.is_retired_provider(provider) {
            return false;
        }
        let Ok(mut breakers) = self.breakers.lock() else {
            return true;
        };
        let now = Instant::now();
        let Some(b) = breakers.get_mut(provider) else {
            return true;
        };
        self.refresh(b, now);
        match b.state {
            BreakerState::Closed => true,
            BreakerState::Open => false,
            BreakerState::HalfOpen => {
                if b.probes == 0 {
                    false
                } else {
                    b.probe_spent_at = Some(now);
                    b.probes -= 1;
                    true
                }
            }
        }
    }

    /// Current breaker state, running the `Open → HalfOpen` refresh first.
    ///
    /// Read-only: spends no probe, so it is safe to call for a metric or a log
    /// line where [`Resilience::is_usable`] would not be.
    #[must_use]
    pub fn breaker_state(&self, provider: &str) -> BreakerState {
        if self.is_retired_provider(provider) {
            return BreakerState::Open;
        }
        let Ok(mut breakers) = self.breakers.lock() else {
            return BreakerState::Closed;
        };
        let Some(b) = breakers.get_mut(provider) else {
            return BreakerState::Closed;
        };
        self.refresh(b, Instant::now());
        b.state
    }

    /// Time left before an open breaker admits its next probe, or `None` when
    /// the provider is not behind an open breaker.
    ///
    /// A **retired** provider reports `None` rather than a duration: nothing
    /// recovers it except a restart, so any number here would be a lie with a
    /// clock attached. A live open breaker reports `opened_at + reset_window`
    /// — the same value `refresh` compares against, so the two cannot drift.
    ///
    /// This is what the attempt loop hands back as `earliest_skipped` when it
    /// skips a target behind an open breaker. Without it the client was told
    /// `503` with no `Retry-After` at all, which reads as "the gateway is
    /// broken" and an agent that retries immediately just re-walks the same
    /// cooling chain.
    #[must_use]
    pub fn breaker_remaining(&self, provider: &str) -> Option<Duration> {
        if self.is_retired_provider(provider) {
            return None;
        }
        let Ok(mut breakers) = self.breakers.lock() else {
            return None;
        };
        let b = breakers.get_mut(provider)?;
        let now = Instant::now();
        self.refresh(b, now);
        if b.state != BreakerState::Open {
            return None;
        }
        let until = b.opened_at + self.reset_window(b.class, b.open_cycles);
        Some(until.saturating_duration_since(now))
    }

    /// Records one provider-scoped failure, opening the circuit at
    /// `class.threshold()`.
    ///
    /// A failed half-open probe re-opens immediately and counts as one open
    /// cycle, so the next window is longer — the backoff escalation that stops
    /// a provider which is not actually recovering from being re-probed on a
    /// fixed interval forever.
    pub fn record_provider_failure(&self, provider: &str, class: BreakerClass) {
        let Ok(mut breakers) = self.breakers.lock() else {
            return;
        };
        let now = Instant::now();
        let b = breakers.entry(Strng::from(provider)).or_insert(Breaker {
            state: BreakerState::Closed,
            class,
            failures: 0,
            opened_at: now,
            open_cycles: 0,
            probes: HALF_OPEN_PROBES,
            probe_spent_at: None,
        });
        b.class = class;
        if b.state == BreakerState::Open {
            return;
        }
        b.failures = b.failures.saturating_add(1);
        if b.state == BreakerState::HalfOpen {
            b.open_cycles = b.open_cycles.saturating_add(1);
            open_now(b, now);
        } else if b.failures >= class.threshold() {
            open_now(b, now);
        }
    }

    /// Records one provider-scoped success.
    ///
    /// A success out of `Open` or `HalfOpen` closes the circuit outright and
    /// clears the cycle count: a probe that worked is proof the provider is
    /// back, and letting the escalation survive a recovery would make the next
    /// unrelated blip wait twice as long for no reason. In `Closed` the count
    /// decays by one rather than resetting, so an intermittent provider is not
    /// declared healthy by a single lucky call.
    pub fn record_provider_success(&self, provider: &str) {
        let Ok(mut breakers) = self.breakers.lock() else {
            return;
        };
        let Some(b) = breakers.get_mut(provider) else {
            return;
        };
        if b.state == BreakerState::Closed {
            b.failures = b.failures.saturating_sub(1);
        } else {
            b.state = BreakerState::Closed;
            b.failures = 0;
            b.open_cycles = 0;
        }
    }

    /// Closes a `HalfOpen` breaker when a streamed probe shows its first byte.
    ///
    /// A stream's success is otherwise credited only when its body ends (R5),
    /// and a half-open breaker admits one probe. A long stream would keep every
    /// other caller refused for its whole length, so the first byte stands in
    /// for the verdict: the provider has answered. A cut later still settles
    /// through `settle_stream` and reopens the breaker. Any other state is left
    /// alone, so an open breaker is not closed by a stream that started before
    /// it tripped.
    pub fn credit_first_byte(&self, provider: &str) {
        let Ok(mut breakers) = self.breakers.lock() else {
            return;
        };
        let Some(b) = breakers.get_mut(provider) else {
            return;
        };
        if b.state == BreakerState::HalfOpen {
            b.state = BreakerState::Closed;
            b.failures = 0;
            b.open_cycles = 0;
        }
    }

    /// `Open → HalfOpen` once the (escalated) window has elapsed.
    ///
    /// Also re-arms a `HalfOpen` breaker whose probe was spent and never
    /// answered, once the same window has elapsed again.
    ///
    /// The probe budget is one, and a probe is spent the moment `is_usable`
    /// admits it — before the dispatch it is spent *on*. Not every dispatch
    /// leaves a verdict on the breaker: a 429 charges the model lockout and
    /// returns to the fallback chain, a 402 charges the pool, a client that
    /// hangs up settles the stream, and the pre-dispatch filter in
    /// `routes::order` used to spend one for a request it never made. In every
    /// one of those cases the breaker was left half-open with `probes == 0`,
    /// `refresh` is the only function that moves an `Open` breaker (it leaves
    /// `HalfOpen` alone), so nothing would ever admit another probe and the
    /// provider would stay out of rotation for the life of the process —
    /// unrecoverable, which is a worse failure than the one the breaker was
    /// opened for.
    ///
    /// Re-arming after the same window is the bounded repair: the provider is
    /// not declared healthy (that is what `record_provider_success` is for),
    /// and it is not declared dead either (that is `record_provider_failure`,
    /// which escalates the window). It simply becomes **eligible** for one
    /// more probe per window, so a spend with no verdict costs at most one
    /// window of patience rather than the process's lifetime.
    ///
    /// The window is not escalated by the re-arm: `open_cycles` counts
    /// *observed* open cycles, and a probe that returned a 429 has already
    /// been punished by the model lockout the throttle arm charged.
    fn refresh(&self, b: &mut Breaker, now: Instant) {
        let window = self.reset_window(b.class, b.open_cycles);
        match b.state {
            BreakerState::Open => {
                if now.saturating_duration_since(b.opened_at) >= window {
                    b.state = BreakerState::HalfOpen;
                    b.probes = HALF_OPEN_PROBES;
                    b.probe_spent_at = None;
                }
            }
            BreakerState::HalfOpen => {
                // An abandoned probe, not a fresh one: `probe_spent_at` is set
                // when the budget is spent and cleared by every terminal
                // verdict, so this fires only when a dispatch never answered.
                let abandoned = b.probes == 0
                    && b.probe_spent_at
                        .is_some_and(|spent| now.saturating_duration_since(spent) >= window);
                if abandoned {
                    b.probes = HALF_OPEN_PROBES;
                    b.probe_spent_at = None;
                }
            }
            BreakerState::Closed => {}
        }
    }

    /// The open window for a class, doubled per completed open cycle and
    /// capped at `1 << BREAKER_BACKOFF_STEPS`. Upstream's
    /// `_effectiveResetTimeout`.
    fn reset_window(&self, class: BreakerClass, open_cycles: u32) -> Duration {
        let base = self.reset_override.unwrap_or_else(|| class.reset());
        let ceiling = base.saturating_mul(1u32 << BREAKER_BACKOFF_STEPS);
        base.saturating_mul(1u32 << open_cycles.min(BREAKER_BACKOFF_STEPS))
            .min(ceiling)
    }

    /// Test-only: shrink the escalation window so escalation and sweep
    /// behaviour are observable without a thirty-minute sleep.
    #[cfg(test)]
    fn with_test_lockout_window(mut self, window: Duration) -> Self {
        self.lock_window = window;
        self
    }

    /// Test-only: override the breaker reset window.
    #[cfg(test)]
    fn with_test_breaker_reset(mut self, reset: Duration) -> Self {
        self.reset_override = Some(reset);
        self
    }

    /// Test-only: shrink the half-open probe window and interval so probe
    /// admission is observable without a two-minute sleep.
    #[cfg(test)]
    fn with_test_probe_timing(mut self, lead: Duration, interval: Duration) -> Self {
        self.probe_lead = lead;
        self.probe_interval = interval;
        self
    }

    // ─── snapshot ─────────────────────────────────────────────────────

    /// Every provider's current resilience state, as one read-only snapshot.
    ///
    /// The control panel's resilience view needs all three tables at once — the
    /// key cooldowns, the `provider:model` lockouts and the provider breakers —
    /// and asking for them one provider at a time would be three locks and
    /// three answers that could disagree with each other between the reads.
    /// This takes each table's lock once and returns a consistent view.
    ///
    /// `providers` is the caller's list of ids to report on: the resilience
    /// table is keyed by whatever failed, and a table that failed on a provider
    /// nobody configured is still worth showing. The caller names the universe
    /// so the panel does not have to guess which ids exist.
    ///
    /// Read-only: no probe is spent, so calling this from a status endpoint
    /// cannot change the routing decision it reports.
    #[must_use]
    pub fn snapshot(&self, providers: &[&str]) -> Vec<ProviderResilience> {
        let now = Instant::now();
        let mut out: Vec<ProviderResilience> = providers
            .iter()
            .map(|p| ProviderResilience {
                provider: (*p).to_owned(),
                ..ProviderResilience::default()
            })
            .collect();

        // One lock per table, one pass each. The tables are independent by
        // construction, so three short critical sections beat one long one that
        // holds every table while a request path waits on it.
        if let Ok(state) = self.state.lock() {
            for (key, cooldown) in state.iter() {
                let remaining = cooldown.until.saturating_duration_since(now);
                if remaining.is_zero() {
                    continue;
                }
                // The key table is keyed by whatever the attempt loop charged:
                // a provider id, or a `provider:model` pair. Both are reported
                // on the provider row they belong to.
                let (provider, model) = split_scope_key(key);
                for row in &mut out {
                    if row.provider == provider {
                        row.coolings.push(ScopeCooling {
                            model: model.map(str::to_owned),
                            remaining,
                            failures: cooldown.failures,
                        });
                    }
                }
            }
        }
        if let Ok(scopes) = self.scopes.lock() {
            for (key, lock) in scopes.locks.iter() {
                let remaining = lock.until.saturating_duration_since(now);
                if remaining.is_zero() {
                    continue;
                }
                let (provider, model) = split_scope_key(key);
                for row in &mut out {
                    if row.provider == provider {
                        row.locks.push(ScopeCooling {
                            model: model.map(str::to_owned),
                            remaining,
                            failures: lock.failures,
                        });
                    }
                }
            }
            for provider in &scopes.retired_providers {
                for row in &mut out {
                    if row.provider == provider.as_ref() {
                        row.retired = true;
                    }
                }
            }
            for key in &scopes.retired_models {
                let (provider, model) = split_scope_key(key);
                for row in &mut out {
                    if row.provider == provider {
                        row.retired_models
                            .push(model.unwrap_or_default().to_owned());
                    }
                }
            }
        }
        if let Ok(breakers) = self.breakers.lock() {
            for (provider, breaker) in breakers.iter() {
                for row in &mut out {
                    if row.provider == provider.as_ref() {
                        row.breaker = breaker.state;
                        row.breaker_failures = breaker.failures;
                        row.breaker_threshold = breaker.class.threshold();
                        row.breaker_reset_secs = self
                            .reset_window(breaker.class, breaker.open_cycles)
                            .as_secs();
                    }
                }
            }
        }
        for row in &mut out {
            // A retired provider reads as an open breaker: that is what the
            // routing path does with it, so the panel shows the same verdict
            // rather than a second naming for one fact.
            if row.retired {
                row.breaker = BreakerState::Open;
            }
            row.coolings.sort_by_key(|c| std::cmp::Reverse(c.remaining));
            row.locks.sort_by_key(|l| std::cmp::Reverse(l.remaining));
            row.retired_models.sort();
        }
        out
    }
}

/// One provider's resilience state, as the control panel reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderResilience {
    /// The provider id.
    pub provider: String,
    /// The provider-scoped circuit breaker.
    pub breaker: BreakerState,
    /// Consecutive provider-scoped failures.
    pub breaker_failures: u32,
    /// Failures before the breaker opens.
    pub breaker_threshold: u32,
    /// How long an open breaker stays open before it admits a probe, in seconds.
    pub breaker_reset_secs: u64,
    /// Key-level cooldowns in force.
    pub coolings: Vec<ScopeCooling>,
    /// `provider:model` lockouts in force.
    pub locks: Vec<ScopeCooling>,
    /// Whether the provider itself is retired — nothing recovers it.
    pub retired: bool,
    /// Models retired under this provider.
    pub retired_models: Vec<String>,
}

/// One cooldown or lockout, and how long it has left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScopeCooling {
    /// The model the scope covers, or `None` for a provider-wide scope.
    pub model: Option<String>,
    /// Time left before the scope is usable again.
    pub remaining: Duration,
    /// Consecutive failures behind it.
    pub failures: u32,
}

/// Splits a resilience table key into its provider and model halves.
///
/// The tables use two key shapes: a bare provider id, and
/// `provider`+U+001F+`model` (see [`model_key`]). A key with no separator is a
/// provider-wide scope, which is reported with no model.
fn split_scope_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('\u{1f}') {
        Some((provider, model)) => (provider, Some(model)),
        None => (key, None),
    }
}

/// Enters `Open` at `now`.
fn open_now(b: &mut Breaker, now: Instant) {
    b.state = BreakerState::Open;
    b.opened_at = now;
    b.probes = 0;
    b.probe_spent_at = None;
}

/// `provider`+`model` as one map key.
///
/// The joiner is U+001F on purpose: model ids carry `/` (`openai/gpt-4o`) and
/// provider ids carry `-`, so the only unambiguous separator is one no registry
/// id contains.
fn model_key(provider: &str, model: &str) -> Strng {
    Strng::from(format!("{provider}\u{1f}{model}"))
}

// ─── upstream fault classification ─────────────────────────────────
//
// The single authoritative answer to *which resilience scope does this
// failure belong to*. `attempt.rs`'s `classify_status_detailed` decides the
// *step* — retry, fail over, or abort — from the status and a bounded body
// scan; everything below decides the *scope* the failure is charged to: key
// cooldown, model lockout, provider breaker, or outright retirement, plus
// the two rotation predicates (`breaker_fault`, `is_credential_refusal`,
// `is_capacity_refusal`) the attempt loop consults before re-asking.
//
// Keeping the signal tables and the verdict in this module — beside the
// tables they charge — is what stops the consumers from drifting: a body
// phrase that means "the allowance is gone" is written down exactly once,
// and `classify_fault`, `charge_failure` and any future classifier-table
// consumer all read the same rows.
// ─────────────────────────────────────────────────────────────────

/// 402 is a payment-required status: a spent allowance, never a rate limit.
/// Upstream reads the same way (`combo/quotaExhaustion.ts`'s status arm), and
/// getting it wrong is expensive — a payment failure re-selected on a 3s
/// backoff is a hot loop against a provider that cannot serve anyone until
/// someone is paid.
pub(crate) const PAYMENT_REQUIRED: u16 = 402;
/// A refused credential: one key's token is bad, not the endpoint's health.
pub(crate) const UNAUTHORIZED: u16 = 401;
pub(crate) const FORBIDDEN: u16 = 403;

/// Rate limit. Also the status that *carries* the quota-vs-throttle split, so
/// it gets a dedicated constant rather than a bare literal at four sites.
pub(crate) const RATE_LIMITED: u16 = 429;

/// The endpoint stopped answering in time — provider-side, like a 5xx.
pub(crate) const REQUEST_TIMEOUT: u16 = 408;

/// 429 bodies that mean the *allowance* is gone, not that the window is full.
///
/// A compact slice of upstream's `CREDITS_EXHAUSTED_SIGNALS`. The one that
/// cannot be dropped is the anchored `"tier has been exhausted"`: a bare
/// `"has been exhausted"` also appears in Gemini's transient 429 body
/// ("Resource has been exhausted (e.g. check quota)."), and matching that turns
/// an RPM blip into a day-long lockout.
pub(crate) const QUOTA_EXHAUSTED_SIGNALS: &[&str] = &[
    "insufficient_quota",
    "insufficient_credits",
    "billing_hard_limit_reached",
    "credit balance is too low",
    "credits exhausted",
    "insufficient credit",
    "insufficient balance",
    "insufficient account balance",
    "payment required",
    "exceeded your current quota",
    "tier has been exhausted",
    "exhausted all your credits",
];

/// 4xx bodies meaning the *account* is permanently gone. A compact slice of
/// upstream's `ACCOUNT_DEACTIVATED_SIGNALS`. Retires the provider: the
/// credential behind the key is dead, so the provider's other models have
/// nothing left to fall back to.
pub(crate) const ACCOUNT_DEACTIVATED_SIGNALS: &[&str] = &[
    "account_deactivated",
    "account has been deactivated",
    "account has been disabled",
    "account has been suspended",
    "this service has been disabled",
    // Groq's own restriction. The account is barred from *every* model on the
    // provider, and the message says so — the same permanent shape as the
    // rows above, which is why it belongs here rather than in its own arm.
    // Measured live 2026-11-29 on 4 of groq's 10 keys: 400
    // `organization_restricted`, "Organization has been restricted. Please
    // reach out to support if you believe this was in error."
    //
    // Unrecognised, it fell through to `Fault::Transient` and the loop
    // re-dispatched the same dead key on a 3 s/6 s escalating cooldown, which
    // is how a chain whose head target is permanently barred reads as
    // `chain_throttled` rather than "this account needs support".
    "organization_restricted",
    "organization has been restricted",
];

/// 404/410 bodies meaning the *model* is retired. A compact slice of upstream's
/// `MODEL_PERMANENTLY_UNAVAILABLE_PATTERNS`, as substrings. Such a model fails
/// on every future request, so a cooldown is just one wasted upstream call per
/// window — and at volume that reads as abuse to the provider.
pub(crate) const MODEL_RETIRED_SIGNALS: &[&str] = &[
    "no longer available",
    "no longer supported",
    "end of life",
    "deprecated",
    "discontinued",
];

/// What one failed attempt means for the resilience layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// 5xx, transport, or an auth refusal: the key's cooldown, plus a tick on
    /// the provider breaker.
    Transient,
    /// 429 with no quota language: seconds, not days. Both the key and the
    /// model take a lockout, at their own widths.
    Throttled,
    /// 402, or a 429 whose body says the allowance is gone: a day-boundary
    /// lockout, and the client is told to come back then.
    QuotaExhausted,
    /// Nothing recovers on a timer.
    Terminal(Terminal),
}

/// Which scope a terminal body retires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Terminal {
    /// The account is gone.
    Provider,
    /// The model is gone.
    Model,
}

/// Whether `status` is evidence about the endpoint rather than the request —
/// the only failures allowed to tick the provider breaker.
///
/// The set is OmniRoute's provider-breaker statuses (408 and 5xx) plus the
/// two auth refusals, which aroute keeps because it has no per-credential
/// cooldown at this layer: for a single-credential provider a revoked key
/// takes the whole endpoint down, and the breaker is what stops every model
/// on it paying one upstream call per request forever. Every other 4xx —
/// 404, 405, 409, 413, 415, 422 — is a verdict on *this request*: the model
/// lockout already scopes it, and a breaker that counted it would open on a
/// client's bad input rather than a sick provider.
#[must_use]
pub(crate) fn breaker_fault(status: u16) -> bool {
    status == UNAUTHORIZED || status == FORBIDDEN || status == REQUEST_TIMEOUT || status >= 500
}

/// Whether `status` is a refusal of *one credential* rather than of the
/// request or the endpoint — the set the executor's per-key cooldowns
/// already charge (401/403 auth strikes, 429 throttle backoff) plus 402,
/// whose spent allowance is likewise per-account. The attempt loop re-asks
/// the same target on these while a sibling credential can still serve —
/// OmniRoute's per-connection retry inside `executeTargetAttempt.ts`, which
/// is what "try every key, then the next model" means. 5xx joins them via
/// [`is_capacity_refusal`]; every other status convicts the request (other
/// 4xx), the endpoint (408, transport), or is terminal, and rotating keys
/// would only re-spend it.
#[must_use]
pub(crate) fn is_credential_refusal(status: u16) -> bool {
    matches!(
        status,
        UNAUTHORIZED | PAYMENT_REQUIRED | FORBIDDEN | RATE_LIMITED
    )
}

/// Whether `status` is a 5xx a *sibling credential* might survive — the
/// capacity half of the credential-rollback set. A per-account queue-full
/// (nvidia's 503 `queue max_wait_ms limit reached`) or a flaky upstream
/// 500/502 is exactly what another key on the same provider can answer, so
/// the loop re-asks the same target on these too, bounded by the same pool
/// budget. The provider breaker still ticks (`breaker_fault` is unchanged):
/// rotation absorbs per-account capacity first, and a genuinely
/// endpoint-wide outage opens the circuit as before. Request-shaped 4xx —
/// including 422 — stay out: they convict the request, and rotating keys
/// would only re-spend the verdict. Transport-synthesized 502s never reach
/// this check: their verdict is marked `from_upstream: false`, because a
/// dead socket is the endpoint's problem and no credential can fix it.
#[must_use]
pub(crate) fn is_capacity_refusal(status: u16) -> bool {
    status >= 500
}

/// Splits a failover into the scope it has to be charged to.
///
/// Order is load-bearing. Terminal is tested first, because a 401 carrying
/// `"account has been deactivated"` would otherwise be charged to the key as an
/// auth refusal and re-probed for the next thirty minutes on a credential that
/// is gone forever. Then 402, which is unconditionally a spent allowance. Then
/// the 429 body split, which is the only place the two throttles diverge.
#[must_use]
pub(crate) fn classify_fault(status: u16, body: &str) -> Fault {
    let lower = body.to_ascii_lowercase();
    if let Some(scope) = classify_terminal(&lower) {
        return Fault::Terminal(scope);
    }
    if status == PAYMENT_REQUIRED
        || (status == RATE_LIMITED && QUOTA_EXHAUSTED_SIGNALS.iter().any(|s| lower.contains(s)))
    {
        return Fault::QuotaExhausted;
    }
    if status == RATE_LIMITED {
        return Fault::Throttled;
    }
    Fault::Transient
}

/// Which scope a terminal body retires, if it is terminal at all.
///
/// The account check runs first and wins: an account that has been deactivated
/// takes its models with it, so retiring one model would leave the rest
/// dispatching into the same wall.
fn classify_terminal(lower: &str) -> Option<Terminal> {
    if ACCOUNT_DEACTIVATED_SIGNALS
        .iter()
        .any(|s| lower.contains(s))
    {
        return Some(Terminal::Provider);
    }
    MODEL_RETIRED_SIGNALS
        .iter()
        .any(|s| lower.contains(s))
        .then_some(Terminal::Model)
}

/// Base cooldown for a quota-exhausted lockout: until the next UTC midnight.
///
/// Upstream's `getMsUntilTomorrow()`. A day boundary is the honest reading of
/// "your allowance is spent" — a three-second backoff step there is what makes
/// the provider get re-selected until the top-up lands. Locating the next day
/// boundary needs only the epoch read, so no calendar dependency comes with it.
#[must_use]
pub fn quota_cooldown() -> Duration {
    quota_cooldown_at(quota_now_secs())
}

/// The wall clock every quota boundary reads.
///
/// One seam for all of them: a test that pins the instant gets the same
/// `now` whether the provider resets at UTC midnight, Pacific midnight, or
/// a month boundary — which is what makes a `gemini` cooldown assertion
/// deterministic at any hour the suite runs.
#[cfg(test)]
fn quota_now_secs() -> u64 {
    QUOTA_COOLDOWN_OVERRIDE.with(|c| c.get()).unwrap_or_else(system_now_secs)
}

/// The production half of [`quota_now_secs`].
#[cfg(not(test))]
fn quota_now_secs() -> u64 {
    system_now_secs()
}

/// Seconds since the Unix epoch, `0` when the clock predates it.
fn system_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where a test run pretends it is when it asks for the day-lockout.
///
/// The answer shrinks toward zero as UTC midnight approaches, so a test that
/// asserts a quota lockout is *long* fails for the last hour of every day. It
/// did: five tests, every night between 23:00 and 00:00 UTC.
#[cfg(test)]
pub(crate) const NOON_TEST: u64 = 12 * 60 * 60;

#[cfg(test)]
thread_local! {
    static QUOTA_COOLDOWN_OVERRIDE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Pins the instant every quota boundary reads for the current thread
/// until the guard drops.
///
/// `# Panics` never: it restores the previous value, so nested use is safe.
#[cfg(test)]
pub(crate) struct QuotaClockGuard(Option<u64>);

#[cfg(test)]
impl QuotaClockGuard {
    pub(crate) fn fixed(at: u64) -> Self {
        let previous = QUOTA_COOLDOWN_OVERRIDE.with(|c| c.replace(Some(at)));
        Self(previous)
    }
}

#[cfg(test)]
impl Drop for QuotaClockGuard {
    fn drop(&mut self) {
        QUOTA_COOLDOWN_OVERRIDE.with(|c| c.set(self.0));
    }
}

/// The day-lockout arithmetic, given a Unix timestamp.
///
/// Split from [`quota_cooldown`] because the answer depends on where in the
/// day it is called: at 23:57 UTC there are 180 seconds of allowance left, not a
/// day. Production wants the real clock; tests want a fixed instant, or they
/// assert against midnight's position on the wall.
fn quota_cooldown_at(unix_secs: u64) -> Duration {
    const DAY: u64 = 24 * 60 * 60;
    Duration::from_secs(DAY - unix_secs % DAY)
}

// ─── Pacific-midnight quota boundary ────────────────────────────────
//
// `America/Los_Angeles` next-midnight, DST-aware, in pure Rust — deliberately
// *not* `jiff`. The workspace already locks `jiff` 1.0.3 (via `rmcp`) with
// `default-features = false`: no bundled tzdb, so a `TimeZone::get(
// "America/Los_Angeles")` would read `/usr/share/zoneinfo`, which a static
// musl build does not have. `tzdb-bundle-always` would fix that by embedding
// the whole IANA database — on the order of a megabyte of `.rodata` — to
// answer one zone's question. The US Pacific rule has been fixed by federal
// law since the 2007 Energy Policy Act — DST starts the second Sunday of
// March at 02:00 local standard time and ends the first Sunday of November
// at 02:00 local daylight time — so the honest implementation is the rule
// itself: no deps, correct on every target including musl-static.
//
// The verified consumer is Gemini's free tier, whose daily quota resets at
// midnight Pacific (AI Studio rate-limit docs, RES-01); `providerQuirks.json`
// carries `quotaReset: "pacific_midnight"` for it. Wiring a provider's
// declared `quota_reset` to [`QuotaBoundary::cooldown`] needs the
// `ar-registry` edge `ar-route` does not yet have — that lands with the
// EXEC-04/05 profile plumbing; until then this is the tested primitive they
// call.
// ─────────────────────────────────────────────────────────────────

const SECS_PER_DAY: i64 = 24 * 60 * 60;
/// PST = UTC-8.
const PACIFIC_STANDARD_OFFSET: i64 = -8 * 60 * 60;
/// PDT = UTC-7.
const PACIFIC_DAYLIGHT_OFFSET: i64 = -7 * 60 * 60;

/// Days since 1970-01-01 for a proleptic-Gregorian civil date — Howard
/// Hinnant's `days_from_civil`, valid for every year this proxy will see.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`]: `(year, month, day)` for a day count.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Day-of-month of the `n`th `weekday` (0 = Sunday) in `y`-`m`.
fn nth_weekday_of_month(y: i64, m: u32, weekday: u32, n: u32) -> u32 {
    // 1970-01-01 was a Thursday: `(days + 4) mod 7` is the weekday, Sunday = 0.
    let first_dow = (days_from_civil(y, m, 1) + 4).rem_euclid(7) as u32;
    let first = 1 + (weekday + 7 - first_dow) % 7;
    first + 7 * (n - 1)
}

/// UTC instant of the spring-forward: second Sunday of March, 02:00 PST =
/// 10:00 UTC that day.
fn dst_start_utc(y: i64) -> i64 {
    days_from_civil(y, 3, nth_weekday_of_month(y, 3, 0, 2)) * SECS_PER_DAY + 10 * 60 * 60
}

/// UTC instant of the fall-back: first Sunday of November, 02:00 PDT =
/// 09:00 UTC that day.
fn dst_end_utc(y: i64) -> i64 {
    days_from_civil(y, 11, nth_weekday_of_month(y, 11, 0, 1)) * SECS_PER_DAY + 9 * 60 * 60
}

/// Whether `unix_secs` falls inside US Pacific daylight time.
fn pacific_is_dst(unix_secs: u64) -> bool {
    // The Pacific year containing `t` is the civil year of `t - 8h`; it can
    // only be off by one within hours of New Year, and the transitions it
    // selects between are in March and November — checking the three
    // adjacent years covers every edge.
    let approx = (unix_secs as i64 - 8 * 60 * 60).div_euclid(SECS_PER_DAY);
    let (y, _, _) = civil_from_days(approx);
    (y - 1..=y + 1).any(|yy| {
        let t = unix_secs as i64;
        t >= dst_start_utc(yy) && t < dst_end_utc(yy)
    })
}

/// The Unix instant of the first Pacific midnight strictly after
/// `unix_secs`.
///
/// Local midnight is computed on the wall clock and resolved back to UTC
/// under each candidate offset. The transitions happen at 02:00 local —
/// 09:00/10:00 UTC — so a midnight is never inside a gap or an overlap, and
/// the two candidate instants (07:00 and 08:00 UTC) always sit at least an
/// hour clear of either transition: exactly one offset is consistent.
fn pacific_midnight_after(unix_secs: u64) -> u64 {
    let offset = if pacific_is_dst(unix_secs) {
        PACIFIC_DAYLIGHT_OFFSET
    } else {
        PACIFIC_STANDARD_OFFSET
    };
    let local = unix_secs as i64 + offset;
    let naive = (local.div_euclid(SECS_PER_DAY) + 1) * SECS_PER_DAY;
    for cand in [PACIFIC_STANDARD_OFFSET, PACIFIC_DAYLIGHT_OFFSET] {
        let utc = naive - cand;
        if utc >= 0 && pacific_is_dst(utc as u64) == (cand == PACIFIC_DAYLIGHT_OFFSET) {
            return utc as u64;
        }
    }
    // Unreachable — midnight always exists and exactly one offset is
    // consistent — but a wrong answer here must fail toward the longer wait,
    // never toward zero.
    (naive + 8 * 60 * 60).max(0) as u64
}

/// Base cooldown for a quota-exhausted lockout on a Pacific-midnight
/// provider: until the next `America/Los_Angeles` midnight.
///
/// Same contract as [`quota_cooldown`], different wall clock: the boundary
/// lands at 08:00 UTC in winter (PST) and 07:00 UTC in summer (PDT), and the
/// day containing a transition is 23 or 25 hours long — the arithmetic is
/// the US DST rule, not a fixed UTC-8.
#[must_use]
pub fn pacific_midnight_cooldown() -> Duration {
    pacific_midnight_cooldown_at(quota_now_secs())
}

/// The Pacific day-lockout arithmetic, given a Unix timestamp — the
/// [`pacific_midnight_cooldown`] twin of [`quota_cooldown_at`].
fn pacific_midnight_cooldown_at(unix_secs: u64) -> Duration {
    // `saturating_sub` covers inputs past `i64::MAX` (where the civil-date
    // math saturates to 0); `.max(1)` keeps the never-zero contract the UTC
    // variant holds — a lockout of zero would fail open.
    Duration::from_secs(pacific_midnight_after(unix_secs).saturating_sub(unix_secs).max(1))
}

/// The Unix instant of the first day of next month, 00:00 UTC, strictly
/// after `unix_secs`.
///
/// Same civil-date math as the Pacific boundary: the month boundary needs
/// no clock beyond the epoch read, and "strictly after" falls out of
/// asking for the *next* month's first day rather than the current one's.
fn monthly_boundary_after(unix_secs: u64) -> u64 {
    let days = unix_secs.div_euclid(SECS_PER_DAY as u64) as i64;
    let (y, m, _) = civil_from_days(days);
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    days_from_civil(ny, nm, 1)
        .saturating_mul(SECS_PER_DAY)
        .max(0) as u64
}

/// The month-boundary lockout arithmetic, given a Unix timestamp.
fn monthly_cooldown_at(unix_secs: u64) -> Duration {
    Duration::from_secs(
        monthly_boundary_after(unix_secs)
            .saturating_sub(unix_secs)
            .max(1),
    )
}

/// Which wall clock a provider's quota windows reset against — the
/// boundary [`QuotaBoundary::cooldown`] computes the wait to.
///
/// The vocabulary is `providerQuirks.json`'s `quotaReset`, mapped by
/// [`quota_boundary_for_target`]: `utc_midnight`, `pacific_midnight`,
/// `rolling_24h`, `monthly`, `rpm_daily`. `Unknown` and absent entries
/// land on [`Self::UtcMidnight`] — the historical behaviour, and the
/// fail-safe direction (a too-long wait costs a delayed retry; a
/// too-short one re-spends the refusal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaBoundary {
    /// Next 00:00 UTC — [`quota_cooldown`].
    UtcMidnight,
    /// Next 00:00 `America/Los_Angeles`, DST-aware —
    /// [`pacific_midnight_cooldown`].
    PacificMidnight,
    /// A rolling 24 hours from the charge — `rolling_24h`, NVIDIA's
    /// observed 429 soft-lock shape. Flat rather than anchored: the
    /// lockout itself is the anchor, since nothing re-dispatches against
    /// the model until it expires.
    Rolling24h,
    /// Next month boundary, 00:00 UTC — `monthly`.
    Monthly,
    /// `rpm_daily`: the *daily* leg resets at UTC midnight, so a
    /// quota-exhausted verdict waits for it. The per-minute leg is a
    /// throttle, not a spent allowance — `classify_fault` routes those
    /// 429s to `Fault::Throttled` and its short lockout, which is where
    /// the rolling-minute window belongs.
    RpmDaily,
}

/// Seconds in the rolling-24h window.
const ROLLING_24H_SECS: u64 = 24 * 60 * 60;

impl QuotaBoundary {
    /// Time until this boundary's next reset, from now.
    #[must_use]
    pub fn cooldown(self) -> Duration {
        // `UtcMidnight` keeps calling `quota_cooldown` itself: it is the
        // historical entry point the tests and docs name, and routing the
        // arm through it keeps one caller of record for the default.
        match self {
            Self::UtcMidnight => quota_cooldown(),
            _ => self.cooldown_at(quota_now_secs()),
        }
    }

    /// The same answer pinned to `unix_secs` — the testable half of
    /// [`Self::cooldown`], mirroring `quota_cooldown_at`.
    #[must_use]
    pub fn cooldown_at(self, unix_secs: u64) -> Duration {
        match self {
            Self::UtcMidnight | Self::RpmDaily => quota_cooldown_at(unix_secs),
            Self::PacificMidnight => pacific_midnight_cooldown_at(unix_secs),
            Self::Rolling24h => Duration::from_secs(ROLLING_24H_SECS),
            Self::Monthly => monthly_cooldown_at(unix_secs),
        }
    }
}

/// The [`QuotaBoundary`] a provider's declared `quotaReset` implies.
///
/// Consulted by `attempt.rs`'s `charge_failure` when a quota-exhausted
/// verdict lands, so `gemini` waits for Pacific midnight (DST-aware),
/// `groq` for the UTC-midnight daily leg of its `rpm_daily` pair, and
/// `nvidia` for its rolling day — with no per-provider branch in the
/// charge path itself.
///
/// The provider-id-plus-URL lookup the charge site uses, for providers the
/// quirks table does not name — a `None` URL is the historical
/// `UtcMidnight` default.
///
/// A `custom_providers` node — `nvidia-alt` pointing at
/// `integrate.api.nvidia.com` — carries no quirks row of its own, but it
/// talks to a host one does. When the provider id has no quirks entry at
/// all, the longest `base_url` substring match inherits that host's
/// `quotaReset`, the same rule
/// [`ar_registry::quirks::QuirkCatalog::reasoning_message_policy_for_base_url`]
/// already applies to reasoning policies. A provider the table *does* name
/// keeps its own declaration even when that is `utc_midnight`: an explicit
/// row is a fact, a URL guess is not.
pub(crate) fn quota_boundary_for_target(
    provider: &str,
    base_url: Option<&str>,
) -> QuotaBoundary {
    use ar_registry::quirks::QuotaReset;
    let catalog = ar_registry::quirks::global();
    let quirks = catalog.get(provider).or_else(|| {
        let url = base_url?.to_ascii_lowercase();
        catalog
            .iter()
            .filter(|(_, q)| !q.base_url.is_empty() && url.contains(q.base_url.as_ref()))
            .max_by_key(|(_, q)| q.base_url.len())
            .map(|(_, q)| q)
    });
    match quirks.map(|q| q.quota_reset) {
        Some(QuotaReset::PacificMidnight) => QuotaBoundary::PacificMidnight,
        Some(QuotaReset::Rolling24h) => QuotaBoundary::Rolling24h,
        Some(QuotaReset::Monthly) => QuotaBoundary::Monthly,
        Some(QuotaReset::RpmDaily) => QuotaBoundary::RpmDaily,
        // `UtcMidnight` and `Unknown` (a spelling this build does not
        // know) both keep the historical default.
        _ => QuotaBoundary::UtcMidnight,
    }
}

impl Default for Resilience {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        BreakerClass, BreakerState, DEFAULT_BASE_BACKOFF, DEFAULT_MAX_BACKOFF, LockReason,
        NOON_TEST, QUOTA_COOLDOWN_CAP, QuotaClockGuard, Resilience, Strng,
        pacific_midnight_after, pacific_midnight_cooldown_at, quota_cooldown,
        quota_cooldown_at,
    };

    /// Noon UTC: half a day of allowance left, so the "waits for the day"
    /// assertions below hold at any hour the suite happens to run.
    const NOON: u64 = NOON_TEST;

    #[test]
    fn quota_cooldown_is_short_at_midnight_which_is_why_tests_pin_the_clock() {
        // The bug this seam exists for. Without an override the function reads
        // the wall clock, so a test asserting "a spent allowance waits for the
        // day" fails whenever the suite happens to run in the last hour of the
        // day — five tests, every night, for a product that is correct.
        assert_eq!(quota_cooldown_at(24 * 60 * 60 - 1), Duration::from_secs(1));
        // Pinned instead, the same assertion holds at any hour.
        let _clock = QuotaClockGuard::fixed(NOON);
        assert_eq!(quota_cooldown(), Duration::from_secs(12 * 60 * 60));
    }

    #[test]
    fn quota_cooldown_counts_down_to_the_next_day_boundary() {
        // The property `quota_cooldown()` depends on, pinned at the two extremes
        // so no run can land on an unlucky hour.
        assert_eq!(quota_cooldown_at(0), Duration::from_secs(24 * 60 * 60));
        assert_eq!(quota_cooldown_at(24 * 60 * 60 - 1), Duration::from_secs(1));
        assert_eq!(quota_cooldown_at(NOON), Duration::from_secs(12 * 60 * 60));
        // Never zero and never negative: a lockout of zero would fail open.
        assert!(quota_cooldown_at(u64::MAX) > Duration::ZERO);
    }

    // Pacific-midnight boundary, 2026 dates (US DST: Mar 8 / Nov 1, 2026).
    // Times are UTC; each pair brackets the 00:00 Pacific instant it names.

    #[test]
    fn pacific_midnight_waits_for_8am_utc_in_winter() {
        // PST is UTC-8: 00:00 Pacific on Jan 16 is 08:00 UTC.
        assert_eq!(pacific_midnight_after(1_768_478_400), 1_768_550_400); // Jan 15 12:00 -> Jan 16 08:00 UTC
        assert_eq!(
            pacific_midnight_cooldown_at(1_768_478_400),
            Duration::from_secs(20 * 60 * 60)
        );
    }

    #[test]
    fn pacific_midnight_waits_for_7am_utc_in_summer() {
        // PDT is UTC-7: 00:00 Pacific on Jul 16 is 07:00 UTC.
        assert_eq!(pacific_midnight_after(1_784_116_800), 1_784_185_200); // Jul 15 12:00 -> Jul 16 07:00 UTC
        assert_eq!(
            pacific_midnight_cooldown_at(1_784_116_800),
            Duration::from_secs(19 * 60 * 60)
        );
    }

    #[test]
    fn pacific_midnight_spans_a_23_hour_spring_forward_day() {
        // Mar 8 2026 is the 23-hour Pacific day: midnight Mar 8 is 08:00 UTC
        // (PST), midnight Mar 9 is 07:00 UTC (PDT) — 23 hours apart.
        let midnight_mar8 = 1_772_956_800; // 2026-03-08 08:00 UTC
        let midnight_mar9 = 1_773_039_600; // 2026-03-09 07:00 UTC
        assert_eq!(midnight_mar9 - midnight_mar8, 23 * 60 * 60);
        // Just after the Mar 8 midnight, the next boundary is Mar 9's.
        assert_eq!(pacific_midnight_after(midnight_mar8 + 1), midnight_mar9);
        // And from before it, the same answer.
        assert_eq!(pacific_midnight_after(midnight_mar8 - 1), midnight_mar8);
    }

    #[test]
    fn pacific_midnight_spans_a_25_hour_fall_back_day() {
        // Nov 1 2026 is the 25-hour Pacific day: midnight Nov 1 is 07:00 UTC
        // (PDT), midnight Nov 2 is 08:00 UTC (PST) — 25 hours apart.
        let midnight_nov1 = 1_793_516_400; // 2026-11-01 07:00 UTC
        let midnight_nov2 = 1_793_606_400; // 2026-11-02 08:00 UTC
        assert_eq!(midnight_nov2 - midnight_nov1, 25 * 60 * 60);
        assert_eq!(pacific_midnight_after(midnight_nov1 + 1), midnight_nov2);
        assert_eq!(pacific_midnight_after(midnight_nov1 - 1), midnight_nov1);
    }

    #[test]
    fn pacific_midnight_is_never_zero_and_tracks_the_rule() {
        // Same contract as the UTC variant: no instant may wait zero.
        assert!(pacific_midnight_cooldown_at(u64::MAX) > Duration::ZERO);
        // Every instant lands strictly inside (0, 25h]: a Pacific day is at
        // most 25 hours long.
        for t in [0, 1_772_956_800, 1_793_516_400, 1_784_116_800, u64::MAX] {
            let d = pacific_midnight_cooldown_at(t).as_secs();
            assert!((1..=25 * 60 * 60).contains(&d), "t={t} d={d}");
        }
    }

    #[test]
    fn reports_cooling_after_failure() {
        let r = Resilience::new();
        r.record_failure("k1", None);
        assert!(r.is_cooling("k1"));
    }

    #[test]
    fn clears_cooldown_on_success() {
        let r = Resilience::new();
        r.record_failure("k1", None);
        r.record_success("k1");
        assert!(!r.is_cooling("k1"));
    }

    #[test]
    fn grows_backoff_with_consecutive_failures() {
        let r = Resilience::with_backoff(Duration::from_secs(1), Duration::from_secs(60));
        let first = r.record_failure("k1", None);
        let second = r.record_failure("k1", None);
        assert!(second > first);
    }

    #[test]
    fn clamps_backoff_at_max() {
        let r = Resilience::with_backoff(Duration::from_secs(1), Duration::from_secs(4));
        let mut last = Duration::ZERO;
        for _ in 0..8 {
            last = r.record_failure("k1", None);
        }
        assert_eq!(last, Duration::from_secs(4));
    }

    #[test]
    fn honors_retry_after_when_longer_than_backoff() {
        let r = Resilience::with_backoff(Duration::from_secs(1), Duration::from_secs(60));
        let got = r.record_failure("k1", Some(Duration::from_secs(30)));
        assert!(got >= Duration::from_secs(30));
    }

    #[test]
    fn prefers_exponential_when_retry_after_shorter() {
        // A provider that always says "retry in 1s" must still escalate, or a
        // hot loop is what the client gets.
        let r = Resilience::with_backoff(Duration::from_secs(1), Duration::from_secs(60));
        let first = r.record_failure("k1", Some(Duration::from_secs(1)));
        let second = r.record_failure("k1", Some(Duration::from_secs(1)));
        assert!(second > first);
    }

    #[test]
    fn keeps_keys_independent() {
        let r = Resilience::new();
        r.record_failure("k1", None);
        assert!(!r.is_cooling("k2"));
    }

    #[test]
    fn counts_consecutive_failures() {
        let r = Resilience::new();
        r.record_failure("k1", None);
        r.record_failure("k1", None);
        assert_eq!(r.failures("k1"), 2);
    }

    #[test]
    fn snapshot_should_report_a_closed_breaker_for_a_healthy_provider() {
        let r = Resilience::new();
        let snap = r.snapshot(&["openai"]);
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].breaker, BreakerState::Closed);
    }

    #[test]
    fn snapshot_should_report_the_model_lockout_under_its_provider() {
        let r = Resilience::new();
        r.lock_model(
            "openai",
            "gpt-4o",
            LockReason::Throttled,
            Duration::from_secs(120),
        );
        let snap = r.snapshot(&["openai"]);
        assert_eq!(snap[0].locks.len(), 1);
        assert_eq!(
            snap[0].locks[0].model.as_deref(),
            Some("gpt-4o"),
            "the lock names the model it covers"
        );
    }

    #[test]
    fn snapshot_should_not_spend_a_half_open_probe() {
        // The snapshot is read by a status endpoint, and spending a probe there
        // would let a dashboard refresh change the routing decision.
        let r = Resilience::with_test_breaker_reset(Resilience::new(), Duration::from_secs(30));
        for _ in 0..12 {
            r.record_provider_failure("openai", BreakerClass::Key);
        }
        assert_eq!(r.breaker_state("openai"), BreakerState::Open);
        let _ = r.snapshot(&["openai"]);
        assert_eq!(
            r.breaker_state("openai"),
            BreakerState::Open,
            "a snapshot must not admit a probe"
        );
    }

    #[test]
    fn retirement_log_should_round_trip_across_restarts() {
        let dir = std::env::temp_dir().join(format!("ar-retire-{}", std::process::id()));
        let path = dir.join("retired.log");
        std::fs::create_dir_all(&dir).unwrap();
        let _ = std::fs::remove_file(&path);

        let r = Resilience::new().with_retirement_log(path.clone());
        r.retire_model("nvidia", "dead-model");
        r.retire_provider("gone-provider");
        drop(r);

        // A fresh table — the restart — replays the file and holds both
        // verdicts without spending a single upstream call to relearn them.
        let restarted = Resilience::new().with_retirement_log(path);
        assert!(restarted.is_retired_model("nvidia", "dead-model"));
        assert!(restarted.is_retired_provider("gone-provider"));
        assert!(!restarted.is_retired_model("nvidia", "live-model"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_should_report_a_retired_provider_as_an_open_breaker() {
        let r = Resilience::new();
        r.retire_provider("openai");
        let snap = r.snapshot(&["openai"]);
        assert!(snap[0].retired);
        assert_eq!(
            snap[0].breaker,
            BreakerState::Open,
            "a retired provider is what the routing path sees"
        );
    }

    #[test]
    fn locks_one_model_without_locking_its_sibling() {
        // The whole reason the lockout table exists: a provider serving five
        // models loses one of them, not all five.
        let r = Resilience::new();
        let applied = r.lock_model("p", "dead", LockReason::Throttled, Duration::from_secs(120));
        assert_eq!(applied, Duration::from_secs(120));
        assert!(r.is_cooling_for("p", "dead"));
        assert!(
            !r.is_cooling_for("p", "alive"),
            "sibling model keeps serving"
        );
        assert!(!r.is_cooling("p"), "the provider key never cooled");
    }

    #[test]
    fn preserves_a_longer_existing_lock() {
        let r = Resilience::new();
        let long = r.lock_model(
            "p",
            "m",
            LockReason::QuotaExhausted,
            quota_cooldown_at(NOON),
        );
        assert!(long > Duration::from_secs(3600));
        let later = r.lock_model("p", "m", LockReason::Throttled, Duration::from_secs(120));
        assert!(
            later > Duration::from_secs(120),
            "a small later cooldown must not shorten a long lock, got {later:?}"
        );
    }

    #[test]
    fn quota_lockout_outlives_a_throttled_one() {
        let r = Resilience::new();
        let throttled = r.lock_model("p", "a", LockReason::Throttled, Duration::from_secs(120));
        let quota = r.lock_model(
            "p",
            "b",
            LockReason::QuotaExhausted,
            quota_cooldown_at(NOON),
        );
        assert_eq!(throttled, Duration::from_secs(120));
        assert!(
            quota > Duration::from_secs(3600),
            "a spent allowance waits for the day"
        );
        assert!(quota <= QUOTA_COOLDOWN_CAP);
    }

    #[test]
    fn an_exact_lock_does_not_escalate() {
        // The upstream-stated window is the answer: it must not double on
        // each refusal, or a 60s window walks back to the day boundary.
        let r = Resilience::new();
        let first = r.lock_model_exact(
            "p",
            "m",
            LockReason::QuotaExhausted,
            Duration::from_secs(60),
        );
        let second = r.lock_model_exact(
            "p",
            "m",
            LockReason::QuotaExhausted,
            Duration::from_secs(60),
        );
        let third = r.lock_model_exact(
            "p",
            "m",
            LockReason::QuotaExhausted,
            Duration::from_secs(60),
        );
        assert_eq!(first, Duration::from_secs(60));
        assert_eq!(second, Duration::from_secs(60));
        assert_eq!(third, Duration::from_secs(60));
    }

    #[test]
    fn an_exact_lock_does_not_shorten_a_longer_one() {
        // Same guard as `lock_model`: a caller offering a small window
        // cannot cut a long lock short.
        let r = Resilience::new();
        let long = r.lock_model(
            "p",
            "m",
            LockReason::QuotaExhausted,
            quota_cooldown_at(NOON),
        );
        let exact = r.lock_model_exact(
            "p",
            "m",
            LockReason::QuotaExhausted,
            Duration::from_secs(60),
        );
        assert!(long > Duration::from_secs(3600));
        assert!(
            exact > Duration::from_secs(300),
            "an exact 60s lock shortened a day-long one, got {exact:?}"
        );
    }

    #[test]
    fn repeated_quota_failures_are_capped_at_a_day() {
        // Escalation asks for more than a day after one repeat; the cap is what
        // stops a quota-exhausted model from being locked out for a week.
        let r = Resilience::new();
        let mut last = Duration::ZERO;
        for _ in 0..6 {
            last = r.lock_model(
                "p",
                "m",
                LockReason::QuotaExhausted,
                quota_cooldown_at(NOON),
            );
        }
        assert_eq!(last, QUOTA_COOLDOWN_CAP);
    }

    #[test]
    fn a_model_lock_admits_one_half_open_probe_inside_its_window() {
        // A 2s lock with probe lead 800ms probes during its last ~800ms
        // (`min(applied / 2, lead)` = `min(1s, 800ms)`).
        let r = Resilience::new()
            .with_test_probe_timing(Duration::from_millis(800), Duration::from_millis(80));
        r.lock_model("p", "m", LockReason::Throttled, Duration::from_secs(2));
        assert!(r.is_cooling_for("p", "m"));
        assert!(
            !r.model_lock_probe_open("p", "m"),
            "the lock just started; the probe window has not opened"
        );
        std::thread::sleep(Duration::from_millis(1400));
        assert!(
            r.model_lock_probe_open("p", "m"),
            "inside the window the read-only view reports the probe open"
        );
        assert!(r.spend_model_probe("p", "m"), "the first probe is admitted");
        assert!(
            !r.spend_model_probe("p", "m"),
            "the probe budget is one per interval, not one per request"
        );
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            r.spend_model_probe("p", "m"),
            "the interval re-arms the probe while the lock still runs"
        );
        r.clear_model_lock("p", "m");
        assert!(
            !r.is_cooling_for("p", "m"),
            "a successful probe clears the lock rather than waiting out `until`"
        );
    }

    #[test]
    fn a_half_open_probe_respects_the_other_cooling_arms() {
        // A cooling provider key and a retired model both independently forbid
        // dispatch; neither may be probed around.
        let r = Resilience::new()
            .with_test_probe_timing(Duration::from_millis(800), Duration::from_millis(80));
        r.lock_model("p", "m", LockReason::Throttled, Duration::from_secs(2));
        r.record_failure("p", Some(Duration::from_secs(60)));
        std::thread::sleep(Duration::from_millis(1400));
        assert!(
            !r.spend_model_probe("p", "m"),
            "a cooling key is not probeable through the model lock"
        );

        let r2 = Resilience::new()
            .with_test_probe_timing(Duration::from_millis(800), Duration::from_millis(80));
        r2.lock_model("p", "dead", LockReason::Terminal, Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !r2.spend_model_probe("p", "dead"),
            "a retired model is never probed — nothing recovers it but a restart"
        );
    }

    #[test]
    fn escalation_window_extends_past_the_applied_cooldown() {
        // Window zero: the only thing keeping the escalation alive is the
        // cooldown the previous failure applied.
        let r = Resilience::new().with_test_lockout_window(Duration::ZERO);
        let first = r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(40));
        let second = r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(100));
        assert_eq!(
            (first, second),
            (Duration::from_millis(100), Duration::from_millis(200))
        );
    }

    #[test]
    fn a_refailure_past_the_window_restarts_at_the_base() {
        // The other half of the same rule, and what makes the test above mean
        // something: once the elapsed time is past window+cooldown the count is
        // genuinely a new streak.
        let r = Resilience::new().with_test_lockout_window(Duration::ZERO);
        r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(90));
        let later = r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(50));
        assert_eq!(later, Duration::from_millis(50));
    }

    /// Why the two tests above do not describe the router's path.
    ///
    /// Both call `lock_model` twice inside the cooldown, which is the only
    /// sequence in which `previous` is still present. The router never does
    /// that: `attempt_loop_capped_with_pins` consults `is_cooling_for`
    /// *before* dispatching, and that call runs the same sweep `model_cooling`
    /// does. So the question is what the sweep keeps.
    ///
    /// It keeps an expired lock whose last failure is still inside the
    /// escalation window (`window + applied`, the production `LOCKOUT_ESCALATION_WINDOW`
    /// of 30 min). So a refailure after the cooldown elapses now sees `previous`,
    /// `failures` climbs to 2, and the second 429 is charged double the first —
    /// which is what `lock_model`'s doc comment promises and what the code did
    /// not do.
    ///
    /// Note the window is deliberately *not* zeroed here. Zeroing it is what
    /// the two sibling tests do to isolate the window arithmetic; it would also
    /// make this test's 80 ms sleep fall outside `0 + 50ms`, sweeping the entry
    /// and proving nothing about the router's path. The production window is
    /// the one this exercises.
    #[test]
    fn escalation_survives_the_predispatch_seam() {
        let r = Resilience::new(); // production LOCKOUT_ESCALATION_WINDOW
        let first = r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(50));
        assert_eq!(first, Duration::from_millis(50));
        // The router's own check, in the order it makes it: sweep, then dispatch.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !r.is_cooling_for("p", "m"),
            "after the cooldown the target must be routable again — the streak survives but the lock must not"
        );
        // The next refailure, the one the streak was supposed to punish.
        let second = r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(50));
        assert_eq!(
            (first, second),
            (Duration::from_millis(50), Duration::from_millis(100)),
            "the sweep kept the expired lock (its failure is inside the window), \
             so failures reached 2 and the second 429 is charged double the first"
        );
    }

    #[test]
    fn retires_a_terminal_model_instead_of_cooling_it() {
        let r = Resilience::new();
        let applied = r.lock_model("p", "m", LockReason::Terminal, Duration::from_secs(60));
        assert_eq!(
            applied,
            Duration::ZERO,
            "a retirement has no window to report"
        );
        assert!(r.is_retired_model("p", "m"));
        assert!(r.is_cooling_for("p", "m"));
        assert!(r.model_cooling("p", "m").is_none());
        assert!(!r.is_cooling_for("p", "other"));
    }

    #[test]
    fn retired_provider_makes_the_breaker_unusable() {
        let r = Resilience::new();
        assert!(r.is_usable("p"));
        r.retire_provider("p");
        assert!(!r.is_usable("p"));
        assert_eq!(r.breaker_state("p"), BreakerState::Open);
        assert!(r.is_usable("q"), "a sibling provider is untouched");
    }

    #[test]
    fn breaker_opens_at_the_class_threshold() {
        let r = Resilience::new();
        for _ in 0..BreakerClass::Key.threshold() - 1 {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        assert!(r.is_usable("p"), "one failure short of the threshold");
        r.record_provider_failure("p", BreakerClass::Key);
        assert_eq!(r.breaker_state("p"), BreakerState::Open);
        assert!(!r.is_usable("p"));
    }

    /// The window a skipped-behind-a-breaker target can advertise.
    ///
    /// Before this existed the attempt loop recorded nothing for the breaker
    /// skip and the client got a bare `503` — a response that reads as "the
    /// gateway is broken", so an agent that retries immediately just re-walks
    /// the same cooling chain. The number has to come from the same value
    /// `refresh` compares against, or the advertised window and the real one
    /// drift apart.
    #[test]
    fn an_open_breaker_reports_the_window_it_will_admit_a_probe_in() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_secs(60));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        let remaining = r
            .breaker_remaining("p")
            .expect("an open breaker has a window");
        assert!(
            remaining > Duration::from_secs(50),
            "the window should be most of the 60s reset, not an approximation: {remaining:?}"
        );
        assert!(remaining <= Duration::from_secs(60));

        // A healthy provider has nothing to advertise, and neither does a
        // half-open one: the probe is already admissible.
        assert!(r.breaker_remaining("healthy").is_none());

        // A retired provider must stay `None` rather than advertising a window.
        // Nothing recovers it except a restart, so any number would be a lie
        // with a clock attached.
        let r2 = Resilience::new();
        r2.retire_provider("dead");
        assert!(r2.breaker_remaining("dead").is_none());
    }

    #[test]
    fn oauth_class_trips_before_the_key_class() {
        assert!(BreakerClass::OAuth.threshold() < BreakerClass::Key.threshold());
        assert!(BreakerClass::OAuth.reset() > BreakerClass::Key.reset());
        let oauth = Resilience::new();
        for _ in 0..BreakerClass::OAuth.threshold() {
            oauth.record_provider_failure("p", BreakerClass::OAuth);
        }
        assert_eq!(oauth.breaker_state("p"), BreakerState::Open);
    }

    #[test]
    fn half_open_admits_one_probe_and_a_success_closes() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(30));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        assert!(!r.is_usable("p"), "open short-circuits");
        std::thread::sleep(Duration::from_millis(60));
        assert!(r.is_usable("p"), "half-open admits the probe");
        assert!(!r.is_usable("p"), "the probe budget is one request");
        r.record_provider_success("p");
        assert_eq!(r.breaker_state("p"), BreakerState::Closed);
        assert!(r.is_usable("p"));
    }

    /// A probe spent without a verdict must not be a death sentence.
    ///
    /// A probe is spent the moment `is_usable` admits it, and the spend is not
    /// always followed by a dispatch that records a verdict: a 429 charges the
    /// model lockout and returns to the chain, a 402 charges the pool, and the
    /// routing filter that builds the chain used to spend one for a request it
    /// never made. In every case the breaker was left half-open with
    /// `probes == 0`, and `HalfOpen` had no exit but a verdict — so the
    /// provider sat out of rotation for the life of the process, which is a
    /// worse failure than the outage the breaker was opened for.
    ///
    /// The re-arm is bounded by the same window that admitted the probe, and it
    /// declares neither health nor death: a real failure still re-opens with a
    /// longer window, a real success still closes.
    #[test]
    fn a_probe_spent_without_a_verdict_rearms_after_the_window() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(30));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        std::thread::sleep(Duration::from_millis(45));
        assert!(r.is_usable("p"), "half-open admits the probe");
        assert!(!r.is_usable("p"), "the probe budget is one request");
        assert_eq!(
            r.breaker_state("p"),
            BreakerState::HalfOpen,
            "half-open, not open: nothing declared the provider dead"
        );
        // The dispatch the probe was spent on records nothing on the breaker,
        // so the table has to move on its own.
        std::thread::sleep(Duration::from_millis(45));
        assert!(
            r.is_usable("p"),
            "the elapsed window re-arms the probe: a spend with no verdict is not permanent"
        );
        // The re-arm is a fresh probe, not an amnesty: a real failure re-opens.
        r.record_provider_failure("p", BreakerClass::Key);
        assert_eq!(r.breaker_state("p"), BreakerState::Open);
    }

    /// The two half-open callers, in production order: the routing filter reads
    /// state, the attempt loop spends.
    ///
    /// `routes::order` filters the candidate slice once per candidate per
    /// request; `attempt::attempt_loop` spends once per target it is about to
    /// dispatch. When both spent, the filter consumed the loop's probe on every
    /// request, the loop then refused a target that was one round trip away
    /// from being probed, recorded nothing, and the provider never came back.
    /// The filter reads `breaker_state`; this is the contract it relies on.
    #[test]
    fn the_read_only_gate_a_router_filters_with_must_not_spend_the_loops_probe() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(30));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        std::thread::sleep(Duration::from_millis(45));
        // One read per candidate, as the filter's skip closure does.
        for _ in 0..3 {
            assert_eq!(r.breaker_state("p"), BreakerState::HalfOpen);
        }
        assert!(
            r.is_usable("p"),
            "the attempt loop still owns its probe after the filter ran"
        );
        assert!(!r.is_usable("p"), "and a concurrent caller does not");
    }

    #[test]
    fn credit_first_byte_should_close_half_open_when_the_probe_streams() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(30));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        std::thread::sleep(Duration::from_millis(45));
        assert!(r.is_usable("p"), "the stream's probe is admitted");
        r.credit_first_byte("p");
        assert_eq!(r.breaker_state("p"), BreakerState::Closed);
        assert!(r.is_usable("p"), "a closed breaker admits the next caller");
        assert!(r.is_usable("p"), "and the one after it");
    }

    #[test]
    fn credit_first_byte_should_leave_open_breaker_when_provider_is_down() {
        let r = Resilience::new();
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        r.credit_first_byte("p");
        assert_eq!(r.breaker_state("p"), BreakerState::Open);
    }

    #[test]
    fn a_failed_probe_reopens_with_a_longer_window() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(30));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        std::thread::sleep(Duration::from_millis(45));
        assert!(r.is_usable("p"), "first probe after the base window");
        r.record_provider_failure("p", BreakerClass::Key);
        // The window doubled with the cycle, so 45ms — past the 30ms base,
        // short of the 60ms escalated window — must not admit a probe.
        std::thread::sleep(Duration::from_millis(45));
        assert_eq!(r.breaker_state("p"), BreakerState::Open);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(r.breaker_state("p"), BreakerState::HalfOpen);
    }

    #[test]
    fn breaker_state_does_not_spend_the_probe() {
        let r = Resilience::new().with_test_breaker_reset(Duration::from_millis(20));
        for _ in 0..BreakerClass::Key.threshold() {
            r.record_provider_failure("p", BreakerClass::Key);
        }
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(r.breaker_state("p"), BreakerState::HalfOpen);
        assert_eq!(r.breaker_state("p"), BreakerState::HalfOpen);
        assert!(r.is_usable("p"), "reading the state left the budget intact");
    }

    #[test]
    fn expired_locks_sweep_so_the_table_cannot_grow_without_bound() {
        let r = Resilience::new().with_test_lockout_window(Duration::ZERO);
        r.lock_model("p", "m", LockReason::Throttled, Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(40));
        assert!(r.model_cooling("p", "m").is_none());
    }

    #[test]
    fn a_throttled_lockout_is_capped_at_thirty_minutes() {
        let r = Resilience::new();
        let mut last = Duration::ZERO;
        for _ in 0..8 {
            last = r.lock_model("p", "m", LockReason::Throttled, Duration::from_secs(120));
        }
        assert_eq!(last, super::LOCKOUT_MAX_COOLDOWN);
    }

    #[test]
    fn marks_multi_credential_providers() {
        let r = Resilience::new();
        assert!(!r.is_multi("nvidia"));
        r.mark_multi("nvidia", 2);
        assert!(r.is_multi("nvidia"));
        assert!(!r.is_multi("kimi"), "unmarked providers stay P0-scoped");
    }

    #[test]
    fn an_unavailable_lockout_is_capped_at_the_provider_backoff_ceiling() {
        // docs/22, D1: a flaky model escalates per model, but never past the
        // ceiling the provider cooldown had, so it is not locked for thirty minutes.
        let r = Resilience::new();
        let mut last = Duration::ZERO;
        for _ in 0..20 {
            last = r.lock_model("p", "m", LockReason::Unavailable, DEFAULT_BASE_BACKOFF);
        }
        assert_eq!(last, DEFAULT_MAX_BACKOFF);
    }

    /// The shared-pool table, on the live config's exact shape.
    ///
    /// Three experiential-labs aliases on one credential and one daily
    /// allowance. Before this table existed, exhausting the pool through one
    /// alias left the other two aliases open — the recorded
    /// 1,428,993-tokens-on-2026-11-26 overrun against a 1M/day cap.
    #[test]
    fn three_aliases_over_one_credential_form_one_pool() {
        let r = Resilience::new();
        r.mark_pool(&["experiential-labs", "exp-alpha", "exp-beta"]);
        for alias in ["experiential-labs", "exp-alpha", "exp-beta"] {
            assert_eq!(
                r.pool_of(alias).as_ref(),
                "experiential-labs",
                "every alias reports the same account"
            );
        }
        assert_eq!(r.pool_members("exp-beta").len(), 3);
        assert!(
            r.pool_members("exp-beta")
                .contains(&Strng::from("experiential-labs")),
            "the naming member is in its own pool"
        );

        // A provider nothing grouped is its own pool, which is the answer
        // every provider got before this method existed.
        assert_eq!(r.pool_of("nvidia").as_ref(), "nvidia");
        assert_eq!(r.pool_members("nvidia"), vec![Strng::from("nvidia")]);
    }

    /// A pool of one is not a pool.
    ///
    /// Recording the identity would make `pool_of` name an account that
    /// implies sharing where there is none, and the absent-entry default
    /// already says exactly the right thing.
    #[test]
    fn a_single_member_pool_records_nothing() {
        let r = Resilience::new();
        r.mark_pool(&["solo"]);
        assert_eq!(r.pool_of("solo").as_ref(), "solo");
        assert_eq!(r.pool_members("solo"), vec![Strng::from("solo")]);

        r.mark_pool(&[]);
        assert_eq!(
            r.pool_members("nobody"),
            vec![Strng::from("nobody")],
            "a provider nothing grouped is its own pool, empty list or not"
        );
    }

    /// A spent shared allowance cools every alias, not just the one that got
    /// the 402.
    ///
    /// The lock and the gate have to agree on scope or the lock is decoration:
    /// this is the pair that makes `is_cooling_for` answer "unusable" for an
    /// alias whose own key never saw a single refusal.
    #[test]
    fn a_spent_shared_allowance_cools_every_alias() {
        let r = Resilience::new();
        r.mark_pool(&["experiential-labs", "exp-alpha", "exp-beta"]);

        // Only one alias is charged, through the pool-scoped lock.
        let applied = r.lock_pool_models(
            "exp-alpha",
            "gpt-6-luna",
            LockReason::QuotaExhausted,
            quota_cooldown(),
        );
        assert!(applied > Duration::ZERO);

        for alias in ["experiential-labs", "exp-alpha", "exp-beta"] {
            assert!(
                r.is_cooling_for(alias, "gpt-6-luna"),
                "{alias} shares the exhausted pool and must not be dispatched"
            );
            assert!(
                r.model_cooling(alias, "gpt-6-luna").is_some(),
                "{alias}'s lock is recorded so it can be swept and reported"
            );
        }
    }

    /// The pool arm is per *model*, never pool-wide.
    ///
    /// `experiential-labs` runs two models over one credential, and only one
    /// of them draws the balance the other does not: treating the whole pool
    /// as unusable would retire capacity nothing measured.
    #[test]
    fn a_pool_arm_never_cools_a_sibling_model() {
        let r = Resilience::new();
        r.mark_pool(&["experiential-labs", "exp-alpha"]);
        r.lock_pool_models(
            "experiential-labs",
            "gpt-6-luna",
            LockReason::QuotaExhausted,
            quota_cooldown(),
        );

        assert!(!r.is_cooling_for("experiential-labs", "deepseek-v4.1-flash"));
        assert!(!r.is_cooling_for("exp-alpha", "systemone"));
    }

    /// The gate's pool arm, on the path where the *lock* is not the thing that
    /// saves it.
    ///
    /// `lock_pool_models` walks the pool, so a lock made through it already
    /// lands on every alias's own row. But a member's model can also be locked
    /// on its own — by a non-quota fault, or a lock an operator wrote — and
    /// then the alias whose own row is clean needs the gate to answer
    /// "unusable" anyway. That is what this asserts, and it is the half the
    /// pool walk cannot cover on its own.
    #[test]
    fn the_gate_answers_unusable_for_a_pool_sibling_a_member_locked() {
        let r = Resilience::new();
        r.mark_pool(&["experiential-labs", "exp-alpha", "exp-beta"]);
        // A lock on one alias only, as a plain model-scoped lock makes it.
        r.lock_model(
            "exp-alpha",
            "gpt-6-luna",
            LockReason::Throttled,
            Duration::from_secs(60),
        );
        assert!(!r.is_cooling_for("experiential-labs", "other-model"));
        assert!(
            r.is_cooling_for("experiential-labs", "gpt-6-luna"),
            "the alias's own row is clean, so only the pool arm reports it unusable"
        );
        assert!(r.is_cooling_for("exp-beta", "gpt-6-luna"));
    }
}

#[cfg(test)]
mod exec04_tests {
    use std::time::Duration;

    use super::{
        QuotaBoundary, QuotaClockGuard, NOON_TEST, civil_from_days, days_from_civil,
        monthly_boundary_after, pacific_midnight_cooldown_at, quota_boundary_for_target,
        quota_cooldown_at,
    };

    /// Noon UTC: the instant every boundary assertion below pins to, so a
    /// run at 23:59 cannot land inside the last-hour-of-day trap the guard
    /// exists for.
    const NOON: u64 = NOON_TEST;

    #[test]
    fn quota_boundary_for_target_maps_the_shipped_quota_reset_spellings() {
        // providerQuirks.json as shipped: gemini pacific_midnight, groq
        // rpm_daily, nvidia rolling_24h; everything else keeps UTC.
        assert_eq!(quota_boundary_for_target("gemini", None), QuotaBoundary::PacificMidnight);
        assert_eq!(quota_boundary_for_target("groq", None), QuotaBoundary::RpmDaily);
        assert_eq!(quota_boundary_for_target("nvidia", None), QuotaBoundary::Rolling24h);
        assert_eq!(quota_boundary_for_target("openrouter", None), QuotaBoundary::UtcMidnight);
        assert_eq!(quota_boundary_for_target("no-such-provider", None), QuotaBoundary::UtcMidnight);
    }

    #[test]
    fn quota_boundary_for_target_inherits_the_dispatch_hosts_boundary() {
        // `nvidia-alt` is a custom_providers id the quirks table does
        // not carry; its base URL is nvidia's, so it inherits rolling_24h.
        assert_eq!(
            quota_boundary_for_target(
                "nvidia-alt",
                Some("https://integrate.api.nvidia.com/v1"),
            ),
            QuotaBoundary::Rolling24h
        );
        // An unmatched host keeps the default, and a named provider keeps
        // its own declaration even when the URL would say otherwise.
        assert_eq!(
            quota_boundary_for_target("exp-beta", Some("https://api.experientiallabs.ai")),
            QuotaBoundary::UtcMidnight
        );
        assert_eq!(
            quota_boundary_for_target("openrouter", Some("https://integrate.api.nvidia.com")),
            QuotaBoundary::UtcMidnight,
            "a quirks-named provider's own row wins over the URL"
        );
        assert_eq!(
            quota_boundary_for_target("no-such-provider", None),
            QuotaBoundary::UtcMidnight
        );
    }

    #[test]
    fn rolling24h_is_a_flat_day_from_the_charge() {
        assert_eq!(
            QuotaBoundary::Rolling24h.cooldown_at(NOON),
            Duration::from_secs(24 * 60 * 60)
        );
        // Same answer at any instant: the window is rolling, not a boundary.
        assert_eq!(
            QuotaBoundary::Rolling24h.cooldown_at(0),
            Duration::from_secs(24 * 60 * 60)
        );
    }

    #[test]
    fn monthly_waits_for_the_next_month_boundary() {
        // 2026-07-15 12:00 UTC -> 2026-08-01 00:00 UTC: 16.5 days.
        let jul15_noon = days_from_civil(2026, 7, 15) as u64 * 86_400 + 12 * 60 * 60;
        let boundary = monthly_boundary_after(jul15_noon);
        let (y, m, d) = civil_from_days((boundary / 86_400) as i64);
        assert_eq!((y, m, d), (2026, 8, 1), "next boundary is Aug 1 2026");
        assert_eq!(boundary % 86_400, 0, "a day boundary, not an hour one");
        assert_eq!(
            QuotaBoundary::Monthly.cooldown_at(jul15_noon),
            Duration::from_secs(boundary - jul15_noon)
        );
        assert_eq!(
            QuotaBoundary::Monthly.cooldown_at(jul15_noon),
            Duration::from_secs(16 * 24 * 60 * 60 + 12 * 60 * 60)
        );
        // Exactly on a boundary waits a full month — strictly after, never
        // a zero-length lockout.
        let next = monthly_boundary_after(boundary);
        assert!(next > boundary);
        assert_eq!(
            QuotaBoundary::Monthly.cooldown_at(boundary),
            Duration::from_secs(next - boundary)
        );
        // December rolls the year over.
        let dec15 = days_from_civil(2025, 12, 15) as u64 * 86_400;
        let (y, m, _) = civil_from_days((monthly_boundary_after(dec15) / 86_400) as i64);
        assert_eq!((y, m), (2026, 1), "Dec rolls to January");
    }

    #[test]
    fn rpm_daily_takes_the_utc_midnight_leg() {
        // The daily leg is the quota verdict's boundary; the per-minute
        // leg is a throttle and lives on the Throttled path instead.
        assert_eq!(
            QuotaBoundary::RpmDaily.cooldown_at(NOON),
            quota_cooldown_at(NOON)
        );
        assert_eq!(
            QuotaBoundary::RpmDaily.cooldown_at(NOON),
            Duration::from_secs(12 * 60 * 60)
        );
    }

    #[test]
    fn pacific_midnight_stays_dst_aware_through_the_boundary_enum() {
        // Same instant the dedicated Pacific tests pin: Jul 15 2026 12:00
        // UTC waits 19h for the 07:00 UTC PDT midnight.
        let jul15_noon = 1_784_116_800;
        assert_eq!(
            QuotaBoundary::PacificMidnight.cooldown_at(jul15_noon),
            pacific_midnight_cooldown_at(jul15_noon)
        );
        assert_eq!(
            QuotaBoundary::PacificMidnight.cooldown_at(jul15_noon),
            Duration::from_secs(19 * 60 * 60)
        );
    }

    #[test]
    fn the_clock_guard_pins_every_boundary_arm() {
        // One pinned instant drives all five arms — the seam the
        // charge-failure tests rely on when they assert a gemini cooldown
        // without touching the wall clock.
        let _clock = QuotaClockGuard::fixed(NOON);
        assert_eq!(
            QuotaBoundary::Rolling24h.cooldown(),
            Duration::from_secs(24 * 60 * 60)
        );
        assert_eq!(
            QuotaBoundary::RpmDaily.cooldown(),
            Duration::from_secs(12 * 60 * 60)
        );
        assert_eq!(
            QuotaBoundary::UtcMidnight.cooldown(),
            Duration::from_secs(12 * 60 * 60)
        );
        // Pacific at noon UTC in February waits ~19h for the 08:00 UTC PST
        // midnight — the DST-aware answer, not the fixed UTC-8 guess.
        let pacific = QuotaBoundary::PacificMidnight.cooldown();
        assert!(
            (18 * 60 * 60..=20 * 60 * 60).contains(&pacific.as_secs()),
            "pacific cooldown {pacific:?} should land near the 08:00 UTC boundary"
        );
    }
}
