//! File-mode configuration.
//!
//! P0 is `File` mode only, mirroring `agentgateway`'s `ConfigStoreMode::File`:
//! one YAML file is the whole source of truth, and there is no UI-managed
//! overlay or control plane (docs/00 rules out xDS/HBONE/SPIFFE for P0).
//!
//! Load order matters and matches agentgateway: `$VAR` expansion happens on the
//! raw text *before* YAML parsing, so a secret can live in the environment and
//! never in the file.
//!
//! ```
//! use ar_config::Config;
//!
//! let yaml = "keys:\n  openai: sk-test\nproviders:\n  - id: openai\n    key: openai\n";
//! let cfg = Config::parse(yaml, |name| Ok(Some(format!("<{name}>")))).unwrap();
//! assert_eq!(cfg.providers.len(), 1);
//! ```

#![deny(missing_docs)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ar_compress::{Engine, Intensity, Step};
use ar_registry::CustomProvider;

pub mod glob;
use arc_swap::ArcSwap;
use notify_debouncer_full::notify::{self, RecommendedWatcher, RecursiveMode, Watcher};
use notify_debouncer_full::{DebouncedEvent, Debouncer, FileIdMap, new_debouncer};
use serde::{Deserialize, Serialize};
use tracing::{error, warn};

/// Editors and `sed -i` write a temp file then rename over the target, so the
/// config file's inode changes. A 500ms window collapses the write/rename/chmod
/// storm that produces into one reload.
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(500);

/// Ways loading or reloading a config can fail.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// Path that failed to read.
        path: PathBuf,
        /// Underlying I/O failure.
        source: std::io::Error,
    },
    /// A `$VAR` reference could not be resolved.
    #[error("cannot expand $VAR: {cause}")]
    Expand {
        /// Human-readable reason, taken from the expander.
        cause: String,
    },
    /// The expanded text is not valid YAML, or does not match the schema.
    #[error("invalid config YAML: {source}")]
    Yaml {
        /// Underlying parse failure, including line and column.
        source: serde_yaml::Error,
    },
    /// A reload would swap in a provider whose key variable is empty. The
    /// previous snapshot keeps serving, so no provider goes upstream without a
    /// credential because the file changed.
    #[error(
        "key(s) {keys} resolved to an empty value; the reload was refused and the previous config keeps serving"
    )]
    EmptyApiKeys {
        /// Names of the `keys:` entries whose variables are empty.
        keys: String,
    },
    /// A provider referenced a key name that is not declared under `keys:`.
    #[error("provider {provider:?} references undeclared key {key:?}")]
    UnknownKey {
        /// The provider that holds the dangling reference.
        provider: String,
        /// The key name it referenced.
        key: String,
    },
    /// An OAuth placement URL is not a shape the login flow can use.
    #[error("oauth {provider:?} {field} must be {expectation}, got {url:?}")]
    BadOAuthUrl {
        /// Provider id whose session holds the offending URL.
        provider: String,
        /// Which of the two URL fields was rejected.
        field: &'static str,
        /// The shape that field has to have, spelled for the operator.
        expectation: &'static str,
        /// The value as written, verbatim.
        url: String,
    },
    /// A `limits:` row carries a zero ceiling, which reads as "unlimited" to
    /// the engine and as "stop everything" to the operator who typed it.
    #[error("limits {key:?} {field} must be > 0, got 0")]
    ZeroLimit {
        /// The key the row governs, or "default".
        key: String,
        /// Which arm carried the zero.
        field: &'static str,
    },
    /// The per-target window is not a duration the engine can read.
    #[error("limits {key:?} spend_window {value:?} is not a window")]
    BadLimitWindow {
        /// The key the row governs, or "default".
        key: String,
        /// The window as written.
        value: String,
    },
    /// A target request-capability row has an empty provider-local model id.
    #[error("provider_settings {provider:?} request_capabilities has an empty model id")]
    EmptyCapabilityModel {
        /// Provider id whose request-capability map has an empty key.
        provider: String,
    },
    /// A provider's streaming start budget is not a usable duration.
    #[error("provider_settings {provider:?} stream_start_timeout_secs {value:?} is not a duration")]
    BadStreamStartTimeout {
        /// Provider id whose row carried the bad value.
        provider: String,
        /// The value as written.
        value: String,
    },
    /// The filesystem watcher could not be installed.
    #[error("cannot watch {path}: {cause}")]
    Watch {
        /// Directory or file that could not be watched.
        path: PathBuf,
        /// Underlying watcher failure.
        cause: String,
    },
    /// An OAuth session declares two things at once that cannot both be true.
    ///
    /// A load error rather than a runtime `if`, because each of these reads as a
    /// working config in YAML and behaves as something else on the wire: a
    /// session that both refreshes and dispatches anonymously sends a free-tier
    /// request while holding a refresh token it never uses.
    #[error("oauth {provider:?}: {reason}")]
    ContradictoryOAuth {
        /// Provider id whose session holds the contradiction.
        provider: String,
        /// The two fields that disagree, spelled for the operator.
        reason: &'static str,
    },
}

/// Ways a `compression:` block can be wrong.
///
/// Every arm is a *load* error rather than a silent fallback, because a combo
/// whose engine spelling is wrong would run nothing and report
/// `x-ar-compression: default;engines=-` — which reads on the client exactly
/// like "this combo is not configured to compress".
#[derive(Debug, thiserror::Error)]
pub enum CompressionError {
    /// The engine id is not in the catalog.
    #[error("compression.engine {id:?} is not one of lite, rtk, caveman")]
    UnknownEngine {
        /// The engine id as written.
        id: String,
    },
    /// The engine has one behaviour, so an intensity on it says nothing.
    #[error("compression.engine {engine} has no intensity dial; drop the `intensity` line")]
    NoDial {
        /// The engine that takes no level.
        engine: &'static str,
    },
    /// The engine has a dial, but not at this rung.
    #[error("compression.engine {engine} takes intensity {levels}, not {id:?}")]
    UnknownIntensity {
        /// The engine the level was paired with.
        engine: &'static str,
        /// The levels that engine does offer, weakest first.
        levels: String,
        /// The level as written.
        id: String,
    },
}

/// A credential, kept out of `Debug`/`Display` output.
///
/// A proxy holds live secrets; a stray `{:?}` in a log line or a TOON row would
/// leak them. `Display` is redacted too, so an accidental `{}` is safe as well.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wraps `raw` as a secret.
    pub fn new(raw: &str) -> Self {
        Self(raw.to_string())
    }

    /// Returns the underlying secret. Named loudly so every call site reads as
    /// a decision rather than an accident.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// Routing strategy for a combo.
///
/// Every name `ar-route` can name is nameable here, plus two escape hatches:
/// [`Strategy::Auto`] for the `auto/*` virtual factory and [`Strategy::Deferred`]
/// for a name this build does not know. Both carry the spelling, so a config
/// written against a newer build round-trips instead of failing to parse — a
/// renamed strategy must not make an otherwise-valid file unloadable.
///
/// This type is the *config* vocabulary; `ar-route::Strategy` is the
/// *routing* one and the two tables must agree. Adding a variant here is a
/// one-line change in [`Strategy::parse`] and one in [`Strategy::as_str`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Strategy {
    // ---- lean-routing (P0) ----
    /// First-target ordered list; drain each before the next.
    Priority,
    /// Cycle through targets in order.
    RoundRobin,
    /// Minimize cost per request from the registry price table.
    CostOptimized,
    /// Pin to the last successful provider, then fall back to the rules.
    Lkgp,

    // ---- load-shaped (`targetSorters.ts`) ----
    /// Roulette-wheel draw over each target's weight.
    Weighted,
    /// Keep the configured order and drain the head.
    FillFirst,
    /// Power of two choices: draw two distinct, take the quieter.
    P2c,
    /// Fewest requests served wins, stable on ties.
    LeastUsed,
    /// Uniform draw.
    Random,
    /// Uniform draw over distinct providers.
    StrictRandom,

    // ---- quota-shaped (`quotaStrategies` / `headroomRanking`) ----
    /// Most free fraction of its window wins.
    Headroom,
    /// Soonest window rollover wins.
    ResetWindow,
    /// Most free fraction, discounted as a pool nears exhaustion.
    ResetAware,
    /// Reset-aware score, load-weighted by live in-flight.
    QuotaWeighted,
    /// Deficit-round-robin order by normalised weight.
    QuotaShareFair,
    /// Spends the quota closest to being lost: highest usable fraction per hour
    /// until its window rolls (`expiryFirstAccountSelection.ts`).
    ///
    /// Present here as a combo-level ranking, the way its siblings
    /// (`cost-optimized`, `fill-first`, `strict-random`) already are: the
    /// reference ranks a provider's several OAuth *connections* here, which a
    /// one-key-per-provider model has no home for — audit-notes row (g).
    ExpiryFirst,

    // ---- context-shaped (`promptCacheAffinity` / `sortTargetsByContextSize`) ----
    /// Pure prefix pin: the HRW leader for this conversation.
    ContextRelay,
    /// Largest context window wins.
    ContextOptimized,
    /// Most already-cached prefix tokens, affinity breaking ties.
    CacheOptimized,

    // ---- panel-shaped (`dispatchPrelude`) ----
    /// Panel leader, among the targets the pre-dispatch expansion kept.
    Fusion,
    /// First stage of a chain, among the same kept targets.
    Pipeline,

    /// An `auto/*` virtual-factory spelling, carried verbatim.
    ///
    /// Sixteen weighted factors pick the live strategy per request
    /// (`autoCombo/scoring.ts` + `virtualFactory.ts`); `ar-route` resolves the
    /// name at request time, so the config only has to name the family.
    Auto(String),
    /// A strategy spelling this build does not recognise.
    ///
    /// A typo and an unimplemented feature land here alike, and both parse: a
    /// config naming one degrades to a `501` naming the strategy, never a load
    /// failure that takes the whole proxy down.
    Deferred(String),
}

impl Strategy {
    /// Parses the `config.yaml` spelling.
    ///
    /// Unknown names become [`Strategy::Deferred`] rather than an error, and
    /// anything starting with `auto` becomes [`Strategy::Auto`]. `Copy` is gone
    /// because those two carry the spelling.
    #[must_use]
    pub fn parse(name: &str) -> Self {
        match name {
            "priority" => Self::Priority,
            "round-robin" => Self::RoundRobin,
            "cost-optimized" => Self::CostOptimized,
            "lkgp" => Self::Lkgp,
            "weighted" => Self::Weighted,
            "fill-first" => Self::FillFirst,
            "p2c" => Self::P2c,
            // The aliases are the reference's `normalizeRoutingStrategy`
            // (`routingStrategies.ts:71-73`), which upstream accepts on config
            // input. Resolving them here and in `ar_route::Strategy::parse`
            // keeps a combo ported from an OmniRoute config routable instead of
            // deferred — the two parsers must agree, or the strategy that loads
            // is not the one that routes.
            "least-used" | "usage" => Self::LeastUsed,
            "random" => Self::Random,
            "strict-random" => Self::StrictRandom,
            "headroom" => Self::Headroom,
            "reset-window" | "weekly-reset" | "reset-window-order" => Self::ResetWindow,
            "reset-aware" => Self::ResetAware,
            "quota-weighted" => Self::QuotaWeighted,
            "quota-share" | "quota-share-fair" => Self::QuotaShareFair,
            "expiry-first" => Self::ExpiryFirst,
            "context-relay" => Self::ContextRelay,
            "context-optimized" | "context" => Self::ContextOptimized,
            "cache-optimized" => Self::CacheOptimized,
            "fusion" => Self::Fusion,
            "pipeline" => Self::Pipeline,
            // `auto` itself is the bare form the virtual factory accepts; the
            // explicit `auto/*` names are per-family selectors.
            other if other == "auto" || other.starts_with("auto/") => Self::Auto(other.to_owned()),
            other => Self::Deferred(other.to_owned()),
        }
    }

    /// The spelling used in `config.yaml` and in TOON output.
    ///
    /// Borrows rather than returning `&'static str`: the two escape-hatch
    /// variants own their spelling. Serialize/Deserialize go through
    /// [`Strategy::parse`] and this method, so a config cannot be written in one
    /// spelling and read back as another.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Priority => "priority",
            Self::RoundRobin => "round-robin",
            Self::CostOptimized => "cost-optimized",
            Self::Lkgp => "lkgp",
            Self::Weighted => "weighted",
            Self::FillFirst => "fill-first",
            Self::P2c => "p2c",
            Self::LeastUsed => "least-used",
            Self::Random => "random",
            Self::StrictRandom => "strict-random",
            Self::Headroom => "headroom",
            Self::ResetWindow => "reset-window",
            Self::ResetAware => "reset-aware",
            Self::QuotaWeighted => "quota-weighted",
            Self::QuotaShareFair => "quota-share-fair",
            Self::ExpiryFirst => "expiry-first",
            Self::ContextRelay => "context-relay",
            Self::ContextOptimized => "context-optimized",
            Self::CacheOptimized => "cache-optimized",
            Self::Fusion => "fusion",
            Self::Pipeline => "pipeline",
            Self::Auto(name) | Self::Deferred(name) => name,
        }
    }

    /// Whether this build can route with the named strategy.
    ///
    /// `false` for both escape hatches: `Auto` resolves per request and
    /// `Deferred` does not resolve at all, so neither is a strategy a caller can
    /// predict a verdict from.
    #[must_use]
    pub fn is_routable(&self) -> bool {
        !matches!(self, Self::Auto(_) | Self::Deferred(_))
    }
}

impl From<String> for Strategy {
    fn from(name: String) -> Self {
        Self::parse(&name)
    }
}

impl From<Strategy> for String {
    fn from(strategy: Strategy) -> Self {
        strategy.as_str().to_owned()
    }
}

/// Listen address for the `serve` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    /// Interface to bind. Loopback by default: this is a local proxy.
    pub host: String,
    /// TCP port to bind.
    pub port: u16,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 20128,
        }
    }
}

/// One configured provider instance.
///
/// `key` is a *reference* into the top-level `keys:` map, not a literal. That
/// indirection is what lets several providers share one credential, and it
/// keeps the secret in the environment rather than in this list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCfg {
    /// Provider id; must exist in the `ar-registry` catalog.
    pub id: String,
    /// Name of the entry in `keys:` holding this provider's credential.
    pub key: String,
    /// Further `keys:` entries this provider may dispatch under, tried after
    /// `key` in the order written. One throttled or refused credential moves
    /// traffic to the next instead of cooling the whole provider — the
    /// cycling is the default, not an option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// The models this provider's row admits, as an **allowlist**.
    ///
    /// AR-6. The router accepted and silently discarded this key for its whole
    /// life: an operator writing free-tier constraints believed they were
    /// constraining something. Absent means the registry catalog is the
    /// authority (every model the provider declares), which is every config
    /// written before the field existed. Empty is a *refusal*: the provider is
    /// configured but serves nothing, which is how a row is parked without
    /// deleting its credentials.
    ///
    /// A combo target naming a model outside this list fails **at load**, with
    /// the provider and model named, rather than at request time with a
    /// 404 — a lane the router cannot walk is a config bug, not a runtime one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
}

impl ProviderCfg {
    /// Every `keys:` entry this provider dispatches under, in try order.
    ///
    /// `key` first, then the extras, duplicates removed: a name written
    /// twice would cool twice under one credential and gain nothing.
    #[must_use]
    pub fn key_refs(&self) -> Vec<&str> {
        let mut refs = vec![self.key.as_str()];
        if let Some(extra) = &self.keys {
            for name in extra {
                if !refs.contains(&name.as_str()) {
                    refs.push(name.as_str());
                }
            }
        }
        refs
    }
}

/// One `targets:` entry as written: a bare `provider/model` string, or the
/// same string with a `weight:`.
///
/// The string form is every config written before this field existed, so it has
/// to keep parsing byte for byte. The map form is the only way an operator can
/// say "this one gets more than its share" — the reference carries a `weight`
/// on every combo step (`src/lib/combos/steps.ts:13-56`) and this schema had no
/// way to spell it.
///
/// `untagged` rather than a two-variant enum the caller matches on: there is
/// nothing to match *on*, the two forms collapse into the same `TargetLoad`
/// either way, and an untagged enum is the only spelling serde_yaml accepts for
/// "either a string or this map".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum TargetEntry {
    /// `openai/gpt-5.4` — no opinion about share.
    Bare(String),
    /// `{ target: openai/gpt-5.4, weight: 3 }`.
    Weighted {
        /// The `provider/model` target string.
        target: String,
        /// `Strategy::Weighted` share for this target.
        weight: u32,
    },
}

/// One step inside a combo: the target plus the metadata OmniRoute carries with it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComboStep {
    /// The `provider/model` target string.
    pub target: String,
    /// Optional share when this specific step declared one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    /// Per-step system instruction, meaningful for ordered pipeline steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Freeform tags upstream stored alongside the step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Connection ids this step is restricted to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_connection_ids: Vec<String>,
    /// Whether this step should only be used after the standard targets exhaust quota.
    #[serde(default)]
    pub fallback_only_on_quota_exhaustion: bool,
    /// Label from the step, when upstream stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Step id from upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// A named chain of `provider/model` targets plus the strategy that walks it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Combo {
    /// Combo id; the `model` a client asks for resolves to this.
    pub id: String,
    /// How targets are selected.
    pub strategy: Strategy,
    /// `provider/model` targets, in strategy order.
    pub targets: Vec<String>,
    /// Explicit `weight:` per target string, from the map form of a
    /// `targets:` entry.
    ///
    /// Keyed by the target string rather than held in a parallel vector: a combo
    /// that names one `provider/model` twice is already a no-op duplicate, so
    /// the two entries could not meaningfully carry different shares, and a map
    /// cannot drift out of step with [`Self::targets`] the way a second vector
    /// would. Absent entry = the target said nothing, which is every config
    /// written before this field existed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub weights: BTreeMap<String, u32>,
    /// `provider/model` candidates that feed failover but never win the pick.
    ///
    /// The bench, not a second routing table: entries are appended *after* the
    /// target chain, so a strategy still scores only `targets` and a pool entry
    /// cannot change which provider serves a healthy request. It widens what
    /// happens once the targets refuse, which is the whole of audit F-HIGH-2 —
    /// the live `primary-free` combo lists 2 targets against 7 candidates.
    ///
    /// A bare `provider` with no `/model` is accepted and resolves to that
    /// provider's first model in the registry catalog (`ProviderDef::models`) —
    /// the one case where naming the model would add nothing, since a provider
    /// with a single listed model has exactly one thing it can answer. It is not
    /// a wildcard over the whole catalog, and it is not the `model:` on a
    /// combo-derived dispatch row (that row is overwritten by the target, see
    /// `resolve_target`), so a bare entry does dispatch a model the operator
    /// never spelled out. Deterministic and published in `/v1/models`, but worth
    /// knowing before writing one.
    ///
    /// Absent or empty means no bench, which is every config written before this
    /// field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pool: Vec<String>,
    /// Per-step metadata carried alongside the target list.
    ///
    /// Empty for legacy configs; importers populate it from OmniRoute so a step
    /// can be more than a provider/model string. `steps` preserves prompts,
    /// tags, allowed connection ids, and quota-exhaustion-only moves in the same
    /// order as `targets`, including repeated targets whose step metadata
    /// differs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<ComboStep>,
    /// The engine that compresses this combo's prompts.
    ///
    /// Absent means off, which is what omission means everywhere else in this
    /// schema: no `compression:` block, no compression. A request's
    /// `x-ar-compression` header still wins over it.
    #[serde(default)]
    pub compression: Option<Compression>,
    /// The `fusion` judge: a `provider/model` whose provider synthesizes the
    /// panel into one answer (`fusion.ts::handleFusionChat`'s `judgeModel`).
    ///
    /// Absent means no synthesis, which is the reference's own default: the
    /// panel answers and the first 2xx is returned. Naming a judge turns the
    /// second dispatch on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    /// The context window this combo advertises on `/v1/models`, in tokens.
    ///
    /// A combo id is not a provider id, so the registry cannot look one up, and
    /// the reduced-over-targets answer (`min` of what each target's provider
    /// declares) is frequently far below what the combo actually serves: a
    /// priority chain naming six 1M targets and one 128K bench entry reduces to
    /// 128K, because a request must fit whichever target is reached.
    ///
    /// That reduction is the safe default and stays in force when this is
    /// absent. Naming the real window here is how an operator states the figure
    /// their targets genuinely support, which is a fact about their deployment
    /// that no table in this repository can know.
    ///
    /// `0` and absent mean the same thing — say nothing — because a zero window
    /// is a claim no model makes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u32>,
    /// How many dispatches this combo may spend before the chain gives up.
    ///
    /// AR-3. The router's global cap is [`ar_route::MAX_ATTEMPTS`] (3), which
    /// a five-target lane cannot reach: targets 4 and 5 are unreachable in one
    /// request when the first three dispatch and fail, healthy or not. Naming a
    /// larger number here lets a long lane be walked to its end.
    ///
    /// The ceiling is always `min(fallback_chain.len(), this)`, so a value
    /// larger than the chain is harmless — it is a raise, never a wildcard.
    /// Absent means the global cap, which is every config written before this
    /// field existed, so an omitted value routes exactly as it did.
    ///
    /// Raise it with care: each extra dispatch spends another round trip, and a
    /// lane whose head is dead pays its dead head's latency before it reaches
    /// the target that answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<usize>,
    /// Time-to-first-byte budget for this combo's *streamed* attempts, in
    /// milliseconds.
    ///
    /// Maps onto `ar_route::AttemptResilience::first_byte_window`: a 2xx
    /// stream that produces no byte within the window is failed over to the
    /// next target. `0` and absent both mean the build default (10 s). It
    /// bounds streams only — a non-streamed attempt is already bounded by
    /// the request deadline and
    /// `provider_settings.<id>.stream_start_timeout_secs`, and a combo
    /// naming a value *below* the default accepts that slow heads (a
    /// measured ~97 s TTFT bench entry) will fail over instead of serving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ttft_ms: Option<u32>,
    /// Strict `$0` admission for this combo's whole dispatch chain (D6/D7).
    ///
    /// `true` removes every candidate `ar_registry::free::strictly_free`
    /// cannot prove free — paid SKUs, ToS-dead providers (`mistral`, D10),
    /// and unknown-cost targets alike — *before* the strategy ranks, across
    /// `targets:`, `pool:`, and the failover bench. An exhausted gate is an
    /// explicit `NoCandidates`/503, never a silent fall into a paid
    /// provider. `false` and absent are identical: every config written
    /// before this field existed routes exactly as it did.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub free_only: bool,
    /// The privacy tier this combo's requests require (D5).
    ///
    /// `zdr` admits only candidates whose provider declares
    /// `dataPolicy: "zero_training"` in `providerQuirks.json`; every shipped
    /// provider is `logs_or_trains` or unset, so a `zdr` combo currently
    /// answers the honest empty lane rather than admitting on a guess.
    /// Absent and `free_open` are the same permissive lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_tier: Option<ar_registry::free::PrivacyTier>,
}

impl<'de> Deserialize<'de> for Combo {
    /// Reads the string-or-map `targets:` form, then folds the map entries'
    /// weights into [`Combo::weights`].
    ///
    /// Hand-written because the weight lives in a *sibling* field, and serde has
    /// no way to let a field deserializer populate another one. The wire struct
    /// carries both spellings of the weight so a config round-trips: a bare
    /// target on the way out, a `weights:` map beside it, and a target written
    /// either way on the way back in.
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            id: String,
            strategy: Strategy,
            targets: Vec<TargetEntry>,
            #[serde(default)]
            weights: BTreeMap<String, u32>,
            #[serde(default)]
            pool: Vec<String>,
            #[serde(default)]
            compression: Option<Compression>,
            #[serde(default)]
            judge_model: Option<String>,
            #[serde(default)]
            context_length: Option<u32>,
            #[serde(default)]
            max_attempts: Option<usize>,
            #[serde(default)]
            max_ttft_ms: Option<u32>,
            #[serde(default)]
            steps: Vec<ComboStep>,
            #[serde(default)]
            free_only: bool,
            #[serde(default)]
            privacy_tier: Option<ar_registry::free::PrivacyTier>,
        }

        let wire = Wire::deserialize(d)?;
        let mut weights = wire.weights;
        let targets = wire
            .targets
            .into_iter()
            .map(|entry| match entry {
                TargetEntry::Bare(target) => target,
                TargetEntry::Weighted { target, weight } => {
                    weights.entry(target.clone()).or_insert(weight);
                    target
                }
            })
            .collect();
        Ok(Self {
            id: wire.id,
            strategy: wire.strategy,
            targets,
            weights,
            pool: wire.pool,
            steps: wire.steps,
            compression: wire.compression,
            judge_model: wire.judge_model,
            context_length: wire.context_length,
            max_attempts: wire.max_attempts,
            max_ttft_ms: wire.max_ttft_ms,
            free_only: wire.free_only,
            privacy_tier: wire.privacy_tier,
        })
    }
}

impl Combo {
    /// The `Strategy::Weighted` share declared for `target`, or `1` when the
    /// config named none.
    ///
    /// `1` is what every target used to get, so an unweighted config draws
    /// exactly as it did before: a uniform share is uniform whatever constant it
    /// is, and `ar-server` used to synthesise a per-combo index for exactly this
    /// field, which cancelled in the roulette wheel and did nothing else.
    /// Clamped to `1` because `Candidate::with_weight` treats `0` as `1` anyway;
    /// doing it here means the number a caller reads back is the number that
    /// routes.
    #[must_use]
    pub fn weight_of(&self, target: &str) -> u32 {
        self.weights.get(target).copied().unwrap_or(1).max(1)
    }
}

/// A combo's `compression:` block: which engine, and how hard.
///
/// The engine id and the level both resolve through `ar-compress`, which owns
/// the catalog, so this struct keeps no list of its own to drift — the defect
/// the audit finds in the reference, whose four engine catalogs disagree. The
/// parse is strict on purpose: a wrong spelling is a load error naming the fix,
/// never a silent "nothing ran", which reads on the client exactly like a combo
/// that was never configured to compress.
///
/// ```
/// use ar_config::Config;
/// use ar_compress::{Engine, Intensity};
///
/// let yaml = concat!(
///     "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: priority\n",
///     "    targets: [openai/gpt-5.4]\n    compression: { engine: rtk, intensity: aggressive }\n",
/// );
/// let cfg = Config::parse(yaml, |_| Ok(Some("v".to_owned()))).unwrap();
/// let want = (Engine::Rtk, Some(Intensity::Aggressive));
/// assert_eq!(
///     cfg.combos[0].compression.map(|c| (c.engine, c.level)),
///     Some(want),
/// );
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawCompression", into = "RawCompression")]
pub struct Compression {
    /// The engine that runs.
    pub engine: Engine,
    /// How hard it works. `None` means the engine's own default.
    pub level: Option<Intensity>,
}

impl Compression {
    /// The plan step this setting resolves to.
    ///
    /// No level means the engine's own middle rung, so `engine: lite` alone
    /// compresses exactly as it did before the dial existed.
    #[must_use]
    pub fn step(self) -> Step {
        match self.level {
            Some(level) => Step::at(self.engine, level),
            None => Step::new(self.engine),
        }
    }
}

/// The YAML shape, kept as strings so the error can say *which* spelling is
/// wrong instead of serde reporting a missing enum variant.
#[derive(Deserialize, Serialize)]
struct RawCompression {
    engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    intensity: Option<String>,
}

impl TryFrom<RawCompression> for Compression {
    type Error = CompressionError;

    fn try_from(raw: RawCompression) -> Result<Self, Self::Error> {
        let engine =
            Engine::from_id(&raw.engine).ok_or_else(|| CompressionError::UnknownEngine {
                id: raw.engine.clone(),
            })?;
        let level = match raw.intensity {
            None => None,
            // A no-dial engine with a level is rejected rather than ignored: the
            // reference accepts `codex-responses`/`omniglyph` modes here and
            // drops them, which is how an operator ends up believing a dial is
            // engaged when nothing reads it.
            Some(_) if engine.levels().is_empty() => {
                return Err(CompressionError::NoDial {
                    engine: engine.as_str(),
                });
            }
            Some(id) => {
                let level =
                    Intensity::from_id(&id).ok_or_else(|| CompressionError::UnknownIntensity {
                        engine: engine.as_str(),
                        levels: ladder(engine),
                        id: id.clone(),
                    })?;
                if !engine.levels().contains(&level) {
                    return Err(CompressionError::UnknownIntensity {
                        engine: engine.as_str(),
                        levels: ladder(engine),
                        id,
                    });
                }
                Some(level)
            }
        };
        Ok(Self { engine, level })
    }
}

impl From<Compression> for RawCompression {
    fn from(c: Compression) -> Self {
        Self {
            engine: c.engine.as_str().to_owned(),
            intensity: c.level.map(|l| l.as_str().to_owned()),
        }
    }
}

/// The levels an engine offers, for an error message.
fn ladder(engine: Engine) -> String {
    engine
        .levels()
        .iter()
        .map(|l| l.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// One OAuth session's *placement*, never its secrets.
///
/// AUDIT-REPORT F-CRIT-1's dispatch half. This block says **where** an OAuth
/// session's tokens live and how to renew them; it holds no token, so a
/// committed `config.yaml` cannot leak a credential through it — the same
/// property `keys:` has, and the reason this is not a second `Secret` field.
///
/// * The **access** token is the provider's existing `keys:` entry, i.e.
///   `providers[].key`. No new name is invented for it.
/// * The **refresh** token is a second row, named by [`Self::refresh_key`]. Two
///   rows rather than one JSON blob because `ar_keys::CredentialStore` is
///   name-keyed with a `list_names()` an operator — and `ar doctor` — can read
///   without decrypting anything.
/// * `token_url` is operator-supplied. AGENTS.md forbids inventing provider wire
///   formats, and a refresh endpoint guessed from a provider id is exactly that
///   invention, so this build refuses to refresh rather than guess.
/// * `authorization_url` is the *other* half of the same rule for browser
///   login: without it there is no URL to open, so `ar` login reports
///   `NoAuthorizationUrl` rather than guessing an authorize endpoint. Still
///   operator-supplied, never a per-provider default.
/// * `redirect_uri` is only carried here. Absent means the login flow builds a
///   loopback default of its own (the CLI's listener picks a free port); a
///   plain-http *remote* callback is refused, because an authorization code
///   posted over cleartext to anything but localhost is a code leak.
/// * `client_secret_key` names a *third* credential row — a static
///   `client_secret`, for the providers that are confidential rather than
///   public. `None` is the common case and means PKCE-only. Like every other
///   credential reference here it is a name; the value lives in the store.
///
/// ```
/// use ar_config::Config;
///
/// let yaml = concat!(
///     "keys:\n  codex: $CODEX_ACCESS\nproviders:\n  - id: codex\n    key: codex\n",
///     "oauth:\n  - provider: codex\n    refresh_key: codex_refresh\n",
///     "    token_url: https://auth.example/token\n",
///     "    authorization_url: https://auth.example/authorize\n",
///     "    redirect_uri: http://127.0.0.1:1455/callback\n",
///     "    client_secret_key: codex_client_secret\n",
/// );
/// let cfg = Config::parse(yaml, |name| Ok(Some(format!("synthetic-{name}")))).unwrap();
/// let session = cfg.oauth_for("codex").expect("the session");
/// assert_eq!(session.refresh_key.as_deref(), Some("codex_refresh"));
/// assert_eq!(
///     session.client_secret_key.as_deref(),
///     Some("codex_client_secret"),
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthSession {
    /// Registry provider id this session authenticates. One session per id: a
    /// rotating multi-account setup is several ids, because `ar_route`'s router
    /// addresses a connection by provider id and an id-addressed list is the
    /// only shape it can already route to.
    pub provider: String,
    /// Credential row holding the refresh token.
    ///
    /// `None` (or a row that resolves to nothing) means the session can be
    /// *used* but not renewed, so its first upstream 401 is terminal. `ar
    /// doctor` reports that rather than letting the 401 discover it.
    #[serde(default)]
    pub refresh_key: Option<String>,
    /// Refresh endpoint. Without one the session cannot renew.
    #[serde(default)]
    pub token_url: Option<String>,
    /// Browser-facing authorization endpoint, for a login flow (RFC 6749 §3.1).
    ///
    /// Operator-supplied for the same reason as [`Self::token_url`]: an authorize
    /// endpoint guessed from a provider id is an invented wire format. A session
    /// with none still dispatches with a key it was given; it just cannot be
    /// logged into, and `ar auth login` names the missing field instead of
    /// inventing an endpoint.
    #[serde(default)]
    pub authorization_url: Option<String>,
    /// Redirect the provider lands the person on after they authorize.
    ///
    /// A loopback URI for a same-machine CLI login, and any URI the provider has
    /// registered for a remote one. Paired with [`Self::authorization_url`]: a
    /// login cannot start without both, because the provider refuses a redirect
    /// it does not recognise. Never carries a secret — a redirect is public by
    /// construction, which is what lets the URL travel to another device.
    #[serde(default)]
    pub redirect_uri: Option<String>,
    /// OAuth client id, when the refresh endpoint requires one (RFC 6749 §6).
    #[serde(default)]
    pub client_id: Option<String>,
    /// Credential row holding a static `client_secret`.
    ///
    /// A *third* row, after the access token and the refresh token, for the
    /// providers that are confidential clients rather than PKCE-only public
    /// ones. `None` — the common case — means public client, no secret. The
    /// secret itself is never in this block; only its name is.
    #[serde(default)]
    pub client_secret_key: Option<String>,
    /// Scope requested on refresh, when the provider scopes its tokens.
    #[serde(default)]
    pub scope: Option<String>,
    /// Unix seconds at which the access token expires, when the operator knows.
    ///
    /// An operator hint, not a claim: it enables *proactive* refresh, and its
    /// absence costs one round trip on the 401 path rather than the session.
    /// Nothing reads a machine's clock into this file.
    #[serde(default)]
    pub expires_at: Option<u64>,
    /// Endpoint that mints a device grant (RFC 8628 §3.1).
    ///
    /// Operator-supplied for the same reason as [`Self::token_url`]. Its
    /// presence — together with [`Self::device_poll_url`] — is what makes this a
    /// *device* session, so `ar auth login` picks its mechanism from the config
    /// rather than from a per-provider table.
    #[serde(default)]
    pub device_auth_url: Option<String>,
    /// Endpoint that exchanges a device grant for tokens (RFC 8628 §3.4).
    ///
    /// Paired with [`Self::device_auth_url`]; [`Config::validate`] refuses one
    /// without the other, since a poll URL with nothing to poll surfaces only as
    /// a login timeout.
    #[serde(default)]
    pub device_poll_url: Option<String>,
    /// Dispatch on the provider's anonymous free tier instead of an account.
    ///
    /// Some gateways serve a free model set to an unauthenticated caller against
    /// a constant credential they name themselves (`Bearer anonymous` for Kilo).
    /// With this set the session needs **no** store rows, because there is no
    /// account to hold one — which is the point, the free tier is the tier an
    /// operator reaches for *because* they have no account.
    ///
    /// Refused at load alongside [`Self::refresh_key`] or an authorization
    /// endpoint; requires [`Self::anonymous_editor`].
    #[serde(default)]
    pub anonymous: bool,
    /// Editor name sent on the gateway's editor header when [`Self::anonymous`].
    ///
    /// Not a secret — it is the product name the upstream logs next to a
    /// free-tier request. Still never printed: a value in a config file is no
    /// licence for a log line, and `ar doctor` names the field, not its contents.
    #[serde(default)]
    pub anonymous_editor: Option<String>,
}

/// The operator's catalog-visibility choices: which providers and models
/// `/v1/models` advertises.
///
/// Ported from OmniRoute's runtime switches, which replace the `enabled` flag
/// its static registry does not have. Every OmniRoute provider and model is
/// enabled by construction (docs/12 §1.1); what an operator actually sees is a
/// curated subset decided by these five settings, and none of them existed here
/// before this block — `ar import` reproduced the catalog faithfully and none of
/// the filters layered over it.
///
/// Every setting defaults off, so an unconfigured server serves the whole
/// catalog. That is deliberate: these are opt-in curation, and a proxy that
/// narrowed its own output unasked would be indistinguishable from a broken
/// install.
///
/// ```
/// use ar_config::ModelVisibility;
///
/// let v = ModelVisibility::default();
/// assert!(v.exposes("openai", "gpt-4o"), "unconfigured serves everything");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ModelVisibility {
    /// Providers dropped from the catalog by id, by `-search`-stripped id, or by
    /// alias — OmniRoute's `settings.blockedProviders`
    /// (`noAuthProviders.ts:19-31`).
    ///
    /// A blocked provider stays in `registry.json` and in `providers:`; it is
    /// the listing that drops it. Upstream does the same (`catalog.ts:344`
    /// filters at build time, the registry entry never leaves the tree), and it
    /// is what makes the block reversible — there is nothing to re-add.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_providers: Vec<String>,

    /// Hide models with no documented free tier — OmniRoute's
    /// `settings.hidePaidModels` (`catalogPaidFilter.ts:10-34`).
    ///
    /// The predicate is `ar_registry::free::FreeBudgets::usable`, over the
    /// free-budget table `ar import` already generates from the same upstream
    /// tree — the data was imported and only the filter was missing. Combos are
    /// exempt, matching upstream's own scope caveat (`catalog.ts:345-350`):
    /// a combo's price is a property of its targets, and upstream has no
    /// per-entry pricing lookup to answer it with.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hide_paid_models: bool,

    /// Explicit expose list — OmniRoute's `settings.modelVisibilityAllowlist`.
    /// When non-empty, only models it matches are advertised.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub model_visibility_allowlist: Vec<String>,

    /// Explicit hide list — OmniRoute's `settings.modelVisibilityDenylist`.
    /// Checked before the allowlist, so a deny wins an overlapping allow.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub model_visibility_denylist: Vec<String>,
}

impl ModelVisibility {
    /// Whether `(provider, model)` may be advertised, ignoring the free-tier
    /// filter.
    ///
    /// Port of OmniRoute's `isModelExposureAllowed`
    /// (`modelExposureList.ts:60-73`), including its two defaults: both lists
    /// empty always exposes, and the denylist is consulted first so a deny beats
    /// an overlapping allow. An entry matches either `[model]` or
    /// `provider/model`, exactly upstream — so `gpt-4o` and `openai/*` both work.
    #[must_use]
    pub fn exposes(&self, provider: &str, model: &str) -> bool {
        let deny = normalized(&self.model_visibility_denylist);
        let allow = normalized(&self.model_visibility_allowlist);
        if deny.is_empty() && allow.is_empty() {
            return true;
        }
        let candidates = [model, &*format!("{provider}/{model}")];
        if list_matches_any(&deny, &candidates) {
            return false;
        }
        allow.is_empty() || list_matches_any(&allow, &candidates)
    }

    /// Whether this block is the no-op default, so `Config` can omit it.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Drops blank entries, mirroring upstream's `normalizeList`.
///
/// Upstream filters `v.trim() !== ""` but matches the *untrimmed* string, which
/// means a whitespace-padded entry is kept and then matches nothing. Trimming
/// here instead is the same emptiness rule with the useless padding gone: an
/// entry that survived upstream's filter by carrying only spaces matches no
/// candidate there and matches none here either.
fn normalized(list: &[String]) -> Vec<&str> {
    list.iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// Whether any entry in `list` matches one of `candidates`.
///
/// Exact compare first, glob only when the entry carries a wildcard — the same
/// short-circuit `listMatchesAny` takes (`modelExposureList.ts:38-50`), so the
/// common exact entry costs two string compares and no matcher run.
fn list_matches_any(list: &[&str], candidates: &[&str]) -> bool {
    list.iter().any(|entry| {
        candidates.contains(entry)
            || (glob::has_wildcard(entry) && candidates.iter().any(|c| glob::glob_match(entry, c)))
    })
}

/// Catalog rules for one provider.
///
/// OmniRoute stores these per *connection* (`provider_connections`, `core.ts:220-265`)
/// because one provider can hold several credentials with different allowances.
/// artificial-route has one credential per provider id in this build, so the
/// rules attach to the provider. The field names are upstream's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ProviderSettings {
    /// Model ids this provider must not advertise — OmniRoute's
    /// `provider_specific_data.excludedModels` (`connectionModelRules.ts:53-82`).
    ///
    /// Globs, matched against both `model` and `provider/model` with the same
    /// [`glob`] matcher the allow/deny lists use.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded_models: Vec<String>,
    /// OpenAI chat request capabilities, keyed by the exact provider-local model id.
    ///
    /// These declarations are opt-in. An absent model entry keeps the existing
    /// byte-preserving OpenAI path. `omit_optional_parameters` names only known
    /// OpenAI chat fields whose omission the operator has verified is acceptable
    /// for that target; unknown request fields, messages, and tool schemas are
    /// always preserved. Tool and role declarations are strictly parsed and
    /// carried as metadata; this adapter does not use them to remove or relabel
    /// request content.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub request_capabilities: BTreeMap<String, OpenAiChatCapabilities>,
    /// This provider's streaming start budget, in seconds.
    ///
    /// The window between a dispatch leaving the router and the upstream
    /// sending its first byte. It is a **provider** fact, because it is the
    /// upstream's own time-to-first-byte: `nvidia/z-ai/glm-5.3-flash` has
    /// measured first bytes at 198 s, 278 s and 287 s, so a budget below that
    /// cannot succeed however long the client waits.
    ///
    /// `None` keeps the build-wide default (`ar_exec`'s
    /// `DEFAULT_STREAM_START_TIMEOUT_CAP`, 110 s). The cap only ever applies to
    /// a **streamed** dispatch; a non-streamed one already has the full
    /// `ar_exec` `DEFAULT_START_TIMEOUT` (600 s), because a whole reply
    /// legitimately takes as long as it takes and the cap exists to stop a
    /// *silent* stream from hanging forever.
    ///
    /// A value here **raises** the cap for this provider only. It cannot lower
    /// it below the build-wide default, because the default is the floor every
    /// provider was measured to need and a smaller number is the defect this
    /// field exists to remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_start_timeout_secs: Option<u64>,
}

/// The standard OpenAI chat request shape a capability row describes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiChatShape {
    /// `/v1/chat/completions`: a `messages` array and top-level chat options.
    #[default]
    ChatCompletions,
    /// A provider-specific OpenAI-compatible JSON object rather than a chat
    /// envelope, such as a custom decisions endpoint.
    OpenAiCompatibleObject,
}

/// A known optional OpenAI chat parameter that an operator may explicitly omit.
///
/// This closed enum rejects misspellings at config load and prevents an adapter
/// from deleting an unknown client field. Omission is an explicit compatibility
/// choice because the target will use its own default for that parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiOptionalParameter {
    /// Sampling temperature.
    Temperature,
    /// Nucleus sampling probability.
    TopP,
    /// Presence penalty.
    PresencePenalty,
    /// Frequency penalty.
    FrequencyPenalty,
    /// Random seed.
    Seed,
    /// Whether token log probabilities are returned.
    Logprobs,
    /// Number of top token log probabilities.
    TopLogprobs,
    /// Stop strings.
    Stop,
    /// End-user identifier.
    User,
    /// The reasoning-effort control.
    ///
    /// Not every OpenAI-compatible provider reads it: one that does not
    /// answers `400 Unsupported parameter(s): reasoning` and the whole
    /// request fails. An operator declares the omission per model, the same
    /// way they declare it for `temperature` or `top_p`.
    ///
    /// The control reaches the chat-completions wire under two spellings —
    /// the top-level `reasoning_effort` string and the Responses envelope's
    /// `reasoning` object — and a target that rejects one rejects the other,
    /// so the omission drops both.
    Reasoning,
    /// The `stream_options` object, whose `include_usage` member asks for a
    /// terminal usage frame.
    ///
    /// The router sets this itself on a streaming OpenAI request, because a
    /// provider that is not asked sends no counts at all and the request then
    /// costs nothing on the ledger. A target that rejects the field outright
    /// (`400 Unsupported parameter(s): stream_options`) is not a target whose
    /// usage can be recovered by sending it, so the operator names it here and
    /// the injection is skipped for that model.
    StreamOptions,
}

impl OpenAiOptionalParameter {
    /// The OpenAI chat JSON member this parameter names.
    #[must_use]
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::TopP => "top_p",
            Self::PresencePenalty => "presence_penalty",
            Self::FrequencyPenalty => "frequency_penalty",
            Self::Seed => "seed",
            Self::Logprobs => "logprobs",
            Self::TopLogprobs => "top_logprobs",
            Self::Stop => "stop",
            Self::User => "user",
            Self::Reasoning => "reasoning_effort",
            Self::StreamOptions => "stream_options",
        }
    }
}

/// A message role a model declares it can accept on OpenAI chat requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiMessageRole {
    /// Conversation-wide instruction.
    System,
    /// Application instruction with higher priority than user turns.
    Developer,
    /// End-user input.
    User,
    /// Assistant output or tool call.
    Assistant,
    /// Tool result.
    Tool,
}

/// Validated capabilities for one provider-local OpenAI chat model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case", deny_unknown_fields)]
pub struct OpenAiChatCapabilities {
    /// Describes the request envelope this row covers.
    pub shape: OpenAiChatShape,
    /// Optional fields to omit for this target. Unlisted and unknown fields pass
    /// through unchanged.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub omit_optional_parameters: std::collections::BTreeSet<OpenAiOptionalParameter>,
    /// Whether this model declares support for tool calls; `None` means unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_tool_calls: Option<bool>,
    /// Whether this model declares support for parallel tool calls; `None` means
    /// unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_parallel_tool_calls: Option<bool>,
    /// Message roles this model declares; `None` means the role set is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_roles: Option<std::collections::BTreeSet<OpenAiMessageRole>>,
}

impl ProviderSettings {
    /// Whether `(provider, model)` is excluded by this provider's denylist.
    #[must_use]
    pub fn excludes(&self, provider: &str, model: &str) -> bool {
        let list = normalized(&self.excluded_models);
        if list.is_empty() {
            return false;
        }
        let candidates = [model, &*format!("{provider}/{model}")];
        list_matches_any(&list, &candidates)
    }

    /// This provider's streaming start budget, in seconds.
    ///
    /// `None` means the caller keeps the build-wide default. The number is
    /// returned as written rather than as a `Duration` because `ar-config` does
    /// not depend on the executor that would consume it, and the dependency
    /// must not run backwards.
    #[must_use]
    pub fn stream_start_timeout_secs(&self) -> Option<u64> {
        self.stream_start_timeout_secs
    }
}

/// The whole P0 configuration document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Listen address.
    #[serde(default)]
    pub server: Server,
    /// `keys:` names written as `$VAR`, recorded by [`Config::parse`] before
    /// expansion. An empty expansion is a different fact from a literal `""`, and
    /// only the first one is a missing credential. Not part of the file.
    #[serde(skip)]
    env_declared: Vec<String>,
    /// Declared credentials, keyed by name and `$VAR`-expanded.
    #[serde(default)]
    pub keys: HashMap<String, Secret>,
    /// Configured provider instances.
    #[serde(default)]
    pub providers: Vec<ProviderCfg>,
    /// Providers declared in the file rather than compiled in.
    ///
    /// Merged into the catalog at load, so a new endpoint costs a few lines of
    /// YAML and no rebuild. An `id` that collides with a compiled-in entry is
    /// refused by [`ar_registry::Registry::merge`], which `ar doctor` reports
    /// and `ar serve` refuses.
    #[serde(default)]
    pub custom_providers: Vec<CustomProvider>,
    /// Routing combos.
    #[serde(default)]
    pub combos: Vec<Combo>,
    /// OAuth sessions, matched to providers by id. Holds no secrets — see
    /// [`OAuthSession`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub oauth: Vec<OAuthSession>,
    /// Provider ids that may take over a cut streamed reply, by honouring a trailing
    /// assistant message as prefill. Empty means no continuation anywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continue_on_cut: Vec<String>,
    /// Operator's catalog-visibility choices.
    ///
    /// Every field defaults to the *unfiltered* catalog, which is the same
    /// default OmniRoute's `settings.ts` uses and the reason none of these
    /// settings can change what a client sees until an operator writes one. A
    /// setting that mutated the catalog by default would be a proxy silently
    /// reinterpreting its operator's config.
    #[serde(default, skip_serializing_if = "ModelVisibility::is_default")]
    pub visibility: ModelVisibility,
    /// Per-provider catalog rules, keyed by provider id.
    ///
    /// The home for the one setting that is about a single provider rather than
    /// the whole catalog — OmniRoute's `provider_specific_data.excludedModels`,
    /// which it stores per *connection* and this stores per provider, since a
    /// provider here resolves its credential the same way OmniRoute resolves an
    /// active connection row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_settings: BTreeMap<String, ProviderSettings>,
    /// Request-rate and spend ceilings, per client key.
    ///
    /// The enforcement half of the policy layer: a key over its ceiling is
    /// refused before a byte reaches a provider (429 for the request-rate
    /// arm, 402 for the spend arms). The row is keyed by the client key the
    /// gate authenticates; `default` governs the anonymous bucket and any key
    /// without a row. The spend arms are *cumulative* against the usage
    /// ledger, matching `ar_tokens::Cap`'s own semantics — a rolling daily
    /// window is a different shape and is not claimed here.
    #[serde(default, skip_serializing_if = "Limits::is_empty")]
    pub limits: Limits,
}

/// Request-rate and spend ceilings.
///
/// An absent block is no limits, which is every config written before the
/// block existed: the proxy serves exactly as it did, and the policy layer is
/// opt-in rather than opt-out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The ceiling for the anonymous bucket and for any key without a row.
    /// A `default` that limits nothing (every field `None`) is the same as no
    /// row at all.
    #[serde(default, skip_serializing_if = "Limit::is_empty")]
    pub default: Limit,
    /// Per-key ceilings, keyed by the client key name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, Limit>,
}

impl Limits {
    /// Whether this block limits anything at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.default.is_empty() && self.keys.is_empty()
    }

    /// The ceiling in force for one client key: its own row if present, then
    /// `default`, then the empty limit.
    ///
    /// This is the **display** accessor: it names the row a key carries,
    /// scope and all, which is what a config viewer wants to show. It is not
    /// the accessor an enforcement path wants — that is
    /// [`Limits::for_request`], because a row scoped to one model does not
    /// apply to a request for another.
    #[must_use]
    pub fn for_key(&self, key_id: &str) -> &Limit {
        self.keys.get(key_id).unwrap_or(&self.default)
    }

    /// The row that governs one request, with the scope applied.
    ///
    /// The key's own row wins over the default row, exactly as
    /// [`Limits::for_key`] does, and a row whose `model:` scope names a
    /// different model is skipped: the request falls through to the next row
    /// (key row, then `default`, then nothing).
    ///
    /// **Every arm reads this one accessor.** A row is a unit: its `rpm`, its
    /// key-wide ceilings, its per-target ceilings and its window all belong to
    /// the same row, so a scope that skips the row skips all of them. An
    /// accessor that returned the row *without* the scope would let a scoped
    /// row's arms reach across to the models it does not name — which is
    /// exactly the defect this accessor's shape exists to prevent.
    #[must_use]
    pub fn for_request(&self, key_id: &str, asked: &str) -> &Limit {
        self.keys
            .get(key_id)
            .filter(|row| row.applies_to(asked))
            .or_else(|| Some(&self.default).filter(|row| row.applies_to(asked)))
            .unwrap_or(&NO_LIMIT)
    }
}

/// One ceiling: any subset of the three arms. `None` means that arm is
/// unlimited — the same convention `ar_tokens::Cap` uses, so a config row and
/// a store row read identically.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// Requests per minute, as a token bucket (burst up to `rpm`, refilling
    /// at `rpm` per 60s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm: Option<u32>,
    /// Cumulative spend ceiling in micro-dollars (1_000_000 = $1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_micros: Option<u64>,
    /// Cumulative token ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Fail closed on a model with no pricing row, the same opt-in
    /// `ar_tokens::Cap` carries: a budget cannot police an unknown cost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refuse_unpriced: bool,
    /// Scope for this row: the model (a combo id, or `provider/model`) the
    /// client asked for. `None` governs every request. A scoped row is
    /// skipped for any other model, so the key is unrestricted there.
    ///
    /// The scope governs the **whole row**: its `rpm`, its key-wide ceilings,
    /// its per-target ceilings and its window all belong to it, and a scope
    /// that skips the row skips all of them. Each arm keeps its own *axis*
    /// inside the row — the key-wide arms are measured against the key's whole
    /// spend, and a per-target ceiling against the spend recorded for the
    /// target it names — but the axis is not a second scope.
    ///
    /// The spend measured is still the key's cumulative total — the ledger
    /// records the provider-local model that served a request, not the combo
    /// that was asked for — so this gates *when* the ceiling applies, not
    /// *what* it counts. `rpm` is key-wide on purpose: it is checked before the
    /// body (and so the model) is parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Per-target token ceilings, keyed by `provider/model`.
    ///
    /// The other half of what `model` does not do: `model` scopes *when* a row
    /// applies, and this scopes *what* it counts. A target named here is
    /// measured against the spend recorded for **that target alone** — the
    /// ledger's `provider`/`model` columns, which name the model that served.
    ///
    /// Without this arm a ceiling is always key-wide, so one model that burns a
    /// budget exhausts it for every other model the key can reach, and the
    /// refusal is collateral damage rather than a fact about the model that
    /// spent. A target with no entry here is unchanged: it falls under the
    /// key-wide `tokens` arm, counted over the whole key.
    ///
    /// The entries live in the row `model` scopes, so they apply to the combo
    /// that scope names and to no other — the scope picks the row, and the row
    /// carries these ceilings.
    ///
    /// The key is spelled `provider/model` — the same spelling a combo target
    /// uses, so the operator reads one vocabulary everywhere. The model half may
    /// itself contain `/` (`kilocode/minimax/minimax-m3.1-flash:free`), so the
    /// provider is the **first** segment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_tokens: BTreeMap<String, u64>,
    /// The window the spend arms are measured over, as `24h`.
    ///
    /// `None` — the default — measures them cumulatively, against every token
    /// the key has ever spent. A window makes them **rates** rather than
    /// totals: the ceiling applies to the spend inside the window, so a key
    /// that exceeded it yesterday is inside its budget again today.
    ///
    /// It covers BOTH spend arms — the key-wide `tokens` and the per-target
    /// `model_tokens` — because a window on only one of them is a trap: the
    /// other stays cumulative against an append-only ledger, so it is blown
    /// forever and the window never rescues the key.
    ///
    /// It is read from the row the scope selects (the `keys:` entry when its
    /// scope names the requested model, else `default`), and that one window
    /// measures both arms — so the two can never disagree about which spend is
    /// in force.
    ///
    /// Rolling, not calendar: the window is the last N hours of recorded spend,
    /// not the current hour bucket. A calendar window needs a reset job that
    /// runs while the proxy is up, and a budget that resets only when the proxy
    /// happens to be running is not a budget.
    ///
    /// Off by default: every config written before this arm existed is
    /// cumulative, and this arm is additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_window: Option<String>,
}

/// The limit of a key nothing applies to. Static so `for_request` can hand out
/// a reference when a scoped row is skipped.
static NO_LIMIT: Limit = Limit {
    rpm: None,
    usd_micros: None,
    tokens: None,
    refuse_unpriced: false,
    model: None,
    model_tokens: BTreeMap::new(),
    spend_window: None,
};

impl Limit {
    /// Whether this row applies to a request for `asked`.
    #[must_use]
    pub fn applies_to(&self, asked: &str) -> bool {
        self.model.as_deref().is_none_or(|scope| scope == asked)
    }

    /// Whether this row limits anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rpm.is_none()
            && self.usd_micros.is_none()
            && self.tokens.is_none()
            && !self.refuse_unpriced
            && self.model_tokens.is_empty()
    }

    /// The window the spend arms are measured over, if the row names one and
    /// it parses.
    ///
    /// `None` is the cumulative case, which is also the case for a row that
    /// names an unparseable window — the parse is refused at load, so a row
    /// that reached this point with a bad window is one the config accepted.
    #[must_use]
    pub fn spend_window(&self) -> Option<Duration> {
        self.spend_window.as_deref().and_then(parse_window)
    }
}

/// A window duration, in seconds.
///
/// The config spells it `24h`, `30m`, `90s`, `7d`; a bare number is seconds.
/// The shorthand is the operator's, not the engine's: a budget that says
/// `86400` has to be divided by hand to be read.
#[must_use]
pub fn parse_window(raw: &str) -> Option<Duration> {
    let raw = raw.trim();
    let (digits, factor) = match raw.as_bytes().last()? {
        b's' => (&raw[..raw.len() - 1], 1_u64),
        b'm' => (&raw[..raw.len() - 1], 60),
        b'h' => (&raw[..raw.len() - 1], 3_600),
        b'd' => (&raw[..raw.len() - 1], 86_400),
        _ => (raw, 1),
    };
    let n: u64 = digits.trim().parse().ok()?;
    // A zero window would make every request over budget, which reads as
    // "never" to nobody; a window is a length, and it has to be positive.
    if n == 0 {
        return None;
    }
    Some(Duration::from_secs(n.checked_mul(factor)?))
}

impl Config {
    /// Expands `$VAR` in `yaml` using `lookup`, then parses and validates it.
    ///
    /// `lookup` is injected rather than read from the environment directly so
    /// the expansion path is testable without mutating process-global state.
    /// Expansion fails when a referenced variable is unset: a silently empty
    /// credential would go upstream as an unauthenticated request.
    pub fn parse<F>(yaml: &str, mut lookup: F) -> Result<Self, ConfigError>
    where
        F: FnMut(&str) -> Result<Option<String>, String>,
    {
        // Parse first, expand each string after. Expanding the text before parsing
        // let a secret containing ` #`, `:` or a newline change the document's
        // structure without any error.
        let mut doc: serde_yaml::Value =
            serde_yaml::from_str(yaml).map_err(|source| ConfigError::Yaml { source })?;
        // Keys written as `$VAR` (not literal text) are the ones an operator meant
        // to fill from the environment. Recorded before expansion, while the
        // reference is still visible.
        let from_env = Self::env_declared_keys(&doc);
        Self::expand_scalars(&mut doc, &mut lookup)?;
        let mut cfg: Self =
            serde_yaml::from_value(doc).map_err(|source| ConfigError::Yaml { source })?;
        cfg.validate()?;
        // Loading stays permissive: `doctor` and the first-login flow must be able
        // to read a config whose variable is set but empty. `serve` refuses to start
        // on one (see [`Config::empty_api_keys`]).
        for (name, secret) in &cfg.keys {
            if secret.expose().is_empty() {
                tracing::warn!(key = %name, "credential resolved to an empty value; requests using it go upstream without one");
            }
        }
        cfg.env_declared = from_env;
        Ok(cfg)
    }

    /// API-key providers whose `$VAR` key resolved to nothing, by key name.
    ///
    /// Those providers would go upstream with no credential, and the gateway
    /// would look healthy. An OAuth access row is not listed: an empty one is a
    /// first login that has not happened yet. A literal `""` in the file is not
    /// listed either, because the file says the key is empty on purpose.
    #[must_use]
    pub fn empty_api_keys(&self) -> Vec<&str> {
        self.env_declared
            .iter()
            .filter(|name| {
                self.keys
                    .get(name.as_str())
                    .is_some_and(|secret| secret.expose().is_empty())
                    && self.providers.iter().any(|p| p.key == **name)
            })
            .map(String::as_str)
            .collect()
    }

    /// Names of the `keys:` entries whose value is a string with a `$` in it.
    fn env_declared_keys(doc: &serde_yaml::Value) -> Vec<String> {
        let Some(keys) = doc.get("keys").and_then(serde_yaml::Value::as_mapping) else {
            return Vec::new();
        };
        keys.iter()
            .filter_map(|(name, value)| match (name.as_str(), value.as_str()) {
                (Some(name), Some(text)) if text.contains('$') => Some(name.to_owned()),
                _ => None,
            })
            .collect()
    }

    /// Replaces `$VAR` in every string of `value`, leaving mapping keys and the
    /// document's shape untouched.
    fn expand_scalars<F>(value: &mut serde_yaml::Value, lookup: &mut F) -> Result<(), ConfigError>
    where
        F: FnMut(&str) -> Result<Option<String>, String>,
    {
        match value {
            serde_yaml::Value::String(s) => {
                let expanded =
                    shellexpand::env_with_context(s, |name| lookup(name)).map_err(|e| {
                        ConfigError::Expand {
                            cause: e.to_string(),
                        }
                    })?;
                *s = expanded.into_owned();
            }
            serde_yaml::Value::Sequence(items) => {
                for item in items {
                    Self::expand_scalars(item, lookup)?;
                }
            }
            serde_yaml::Value::Mapping(map) => {
                for (_, v) in map.iter_mut() {
                    Self::expand_scalars(v, lookup)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// [`Config::parse`] with `$VAR` resolved from the process environment.
    pub fn from_env(yaml: &str) -> Result<Self, ConfigError> {
        Self::parse(yaml, |name| {
            std::env::var(name).map(Some).map_err(|e| e.to_string())
        })
    }

    /// Rejects dangling key references, which would otherwise surface as an
    /// unauthenticated upstream call at request time.
    fn validate(&self) -> Result<(), ConfigError> {
        for (provider, settings) in &self.provider_settings {
            if settings
                .request_capabilities
                .keys()
                .any(|model| model.trim().is_empty())
            {
                return Err(ConfigError::EmptyCapabilityModel {
                    provider: provider.clone(),
                });
            }
            // A zero budget would abandon every streamed dispatch to this
            // provider before the socket could answer, which is a config that
            // looks like an intent and is a dead lane. Refused at load rather
            // than discovered on the first request.
            if settings.stream_start_timeout_secs == Some(0) {
                return Err(ConfigError::BadStreamStartTimeout {
                    provider: provider.clone(),
                    value: "0".to_owned(),
                });
            }
        }
        for p in &self.providers {
            if !self.keys.contains_key(&p.key) {
                // An anonymous free tier holds no credential, so demanding a name
                // for one would make a `keys:` entry mandatory for exactly the
                // install the mechanism exists to serve: the one with no account.
                if self.oauth.iter().any(|s| s.provider == p.id && s.anonymous) {
                    continue;
                }
                return Err(ConfigError::UnknownKey {
                    provider: p.id.clone(),
                    key: p.key.clone(),
                });
            }
        }
        for c in &self.custom_providers {
            if !self.keys.contains_key(&c.key_ref) {
                return Err(ConfigError::UnknownKey {
                    provider: c.id.clone(),
                    key: c.key_ref.clone(),
                });
            }
        }
        // A zero ceiling is the one value both the operator and the engine
        // cannot agree on, so it is refused at parse time rather than
        // enforced one way or the other.
        for (name, limit) in
            self.limits
                .keys
                .iter()
                .map(|(k, l)| (k.clone(), l))
                .chain(std::iter::once((
                    "default".to_owned(),
                    &self.limits.default,
                )))
        {
            for (field, zero) in [
                ("rpm", limit.rpm == Some(0)),
                ("usd_micros", limit.usd_micros == Some(0)),
                ("tokens", limit.tokens == Some(0)),
            ] {
                if zero {
                    return Err(ConfigError::ZeroLimit { key: name, field });
                }
            }
            // A per-target ceiling of zero reads as "unlimited" to the engine
            // and as "that model may never be used" to the operator, which is
            // the same ambiguity every other arm refuses at parse.
            for cap in limit.model_tokens.values() {
                if *cap == 0 {
                    return Err(ConfigError::ZeroLimit {
                        key: name,
                        field: "model_tokens",
                    });
                }
                // A ceiling for a target nothing serves is a ceiling that never
                // applies, so the operator believes they capped a model that is
                // in fact uncapped. The check needs the **resolved** target —
                // the provider and the provider-local model the chain will
                // actually ask for — and only the registry knows that, so it
                // belongs to `ar-server`'s load, not to this parse.
            }
            if let Some(window) = &limit.spend_window
                && parse_window(window).is_none()
            {
                return Err(ConfigError::BadLimitWindow {
                    key: name,
                    value: window.clone(),
                });
            }
        }
        for s in &self.oauth {
            if let Some(url) = &s.authorization_url
                && !http_url_ok(url)
            {
                return Err(ConfigError::BadOAuthUrl {
                    provider: s.provider.clone(),
                    field: "authorization_url",
                    expectation: "an http(s) URL with no whitespace",
                    url: url.clone(),
                });
            }
            if let Some(url) = &s.redirect_uri
                && !redirect_uri_ok(url)
            {
                return Err(ConfigError::BadOAuthUrl {
                    provider: s.provider.clone(),
                    field: "redirect_uri",
                    expectation: "an https URL or a loopback http one",
                    url: url.clone(),
                });
            }
            for (field, url, may_placeholder) in [
                ("device_auth_url", &s.device_auth_url, false),
                ("device_poll_url", &s.device_poll_url, true),
            ] {
                if let Some(url) = url
                    && (!http_url_ok(url) || !device_code_placeholder_ok(url, may_placeholder))
                {
                    return Err(ConfigError::BadOAuthUrl {
                        provider: s.provider.clone(),
                        field,
                        expectation: if may_placeholder {
                            "an http(s) URL with no whitespace, whose only brace group is {code}"
                        } else {
                            "an http(s) URL with no whitespace"
                        },
                        url: url.clone(),
                    });
                }
            }
            // Half a device flow is not a slower device flow: one endpoint with no
            // other is a hole the operator only discovers as a login that waits
            // out its whole timeout for a poll that was never going to happen.
            if s.device_auth_url.is_some() != s.device_poll_url.is_some() {
                return Err(ConfigError::ContradictoryOAuth {
                    provider: s.provider.clone(),
                    reason: "a device login needs both device_auth_url and device_poll_url, or neither",
                });
            }
            if s.anonymous {
                if s.anonymous_editor.as_deref().is_none_or(str::is_empty) {
                    return Err(ConfigError::ContradictoryOAuth {
                        provider: s.provider.clone(),
                        reason: "anonymous: true needs an anonymous_editor name; the gateway rejects the request without that header",
                    });
                }
                // A free-tier request has no account behind it, so every account
                // affordance in the same block is dead weight that reads as live.
                if s.refresh_key.is_some() || s.client_secret_key.is_some() {
                    return Err(ConfigError::ContradictoryOAuth {
                        provider: s.provider.clone(),
                        reason: "anonymous: true dispatches on the free tier and holds no account, so refresh_key/client_secret_key cannot be declared",
                    });
                }
                if s.authorization_url.is_some() {
                    return Err(ConfigError::ContradictoryOAuth {
                        provider: s.provider.clone(),
                        reason: "anonymous: true asks no one for consent, so authorization_url cannot be declared",
                    });
                }
            }
        }
        Ok(())
    }

    /// Looks up a declared credential by name, borrowing the caller's name.
    pub fn key(&self, name: &str) -> Option<&Secret> {
        self.keys.get(name)
    }

    /// The OAuth session declared for `provider`, if any.
    ///
    /// Borrowed, so a caller that only wants to *name* the session in a
    /// diagnostic never touches a token — and there is no token here to touch.
    /// First declaration wins: a config listing one id twice has made a choice a
    /// caller cannot predict, and the earlier row is the one the file reads
    /// top-down.
    pub fn oauth_for(&self, provider: &str) -> Option<&OAuthSession> {
        self.oauth.iter().find(|s| s.provider == provider)
    }

    /// The credential *name* a provider id resolves to, from either provider list.
    ///
    /// A compiled-in provider names its key through `providers:`, a custom node
    /// through `custom_providers:`. One lookup for both is what lets a combo
    /// target resolve its key without caring which list declared the id. The
    /// name, not the [`Secret`]: the encrypted store is keyed by it too, so the
    /// caller resolves it against both sources itself.
    #[must_use]
    pub fn key_name(&self, id: &str) -> Option<&str> {
        self.providers
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.key.as_str())
            .or_else(|| {
                self.custom_providers
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| c.key_ref.as_str())
            })
    }

    /// Every credential `id` dispatches under, in try order — the provider's
    /// `key` plus its extras, or the custom provider's one ref. `None` when
    /// the config declares no such provider, same as [`Self::key_name`].
    #[must_use]
    pub fn key_names(&self, id: &str) -> Option<Vec<String>> {
        self.providers
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.key_refs().into_iter().map(String::from).collect())
            .or_else(|| {
                self.custom_providers
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| vec![c.key_ref.clone()])
            })
    }

    /// Whether `id` names a provider this config declares, from either list.
    #[must_use]
    pub fn declares(&self, id: &str) -> bool {
        self.providers.iter().any(|p| p.id == id)
            || self.custom_providers.iter().any(|c| c.id == id)
    }

    /// The `providers:` row for `id`, when the config declares one.
    ///
    /// AR-6: the caller wants a row's `models:` allowlist, which only the
    /// `providers:` list carries — a `custom_providers:` row has no such
    /// column and is not an allowlist of its own. `None` therefore means
    /// "nothing declared an allowlist", which is the field's own default.
    #[must_use]
    pub fn provider(&self, id: &str) -> Option<&ProviderCfg> {
        self.providers.iter().find(|p| p.id == id)
    }
}

/// The device-code placeholder a `device_poll_url` may carry: `{code}`.
const DEVICE_POLL_CODE_PLACEHOLDER: &str = "{code}";

/// Whether `url`'s only brace group is [`DEVICE_POLL_CODE_PLACEHOLDER`], or it has none.
///
/// Some providers address a device grant by path (`/poll/{code}`) rather than by
/// body parameter, and which of the two a given provider does is not derivable
/// from its provider id without inventing a wire format — so the substitution is
/// declared here, in the file an operator already edits, and performed by the
/// executor. That makes the typo worth catching at load: a misspelled group would
/// otherwise be polled verbatim for the whole timeout, and the login would report
/// "expired" rather than naming what was wrong with the config.
///
/// `may_placeholder` is false for `device_auth_url`, which is asked *before* any
/// device code exists — there is nothing there to substitute, so a `{code}` there
/// is a configuration mistake rather than a template.
fn device_code_placeholder_ok(url: &str, may_placeholder: bool) -> bool {
    let mut rest = url;
    let mut seen = false;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            return false;
        };
        if &rest[open..open + close + 1] != DEVICE_POLL_CODE_PLACEHOLDER {
            return false;
        }
        seen = true;
        rest = &rest[open + close + 1..];
    }
    !rest.contains('}') && (may_placeholder || !seen)
}

/// Whether `url` is an `http`/`https` URL with a non-empty authority and no
/// embedded whitespace — the same shape [`ar_registry::CustomProvider`]
/// requires of a base URL, restated because that predicate is a method on a
/// type this crate does not own.
fn http_url_ok(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty() && !rest.starts_with('/') && !url.chars().any(char::is_whitespace)
}

/// Whether `url` is safe to receive an authorization code on.
///
/// `https` anywhere, `http` only on loopback: a cleartext callback to a remote
/// host hands the code to anyone on the path.
fn redirect_uri_ok(url: &str) -> bool {
    if !http_url_ok(url) {
        return false;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return true;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host.starts_with('[') {
        host.split_once(']').map_or(host, |(h, _)| h)
    } else {
        host.split_once(':').map_or(host, |(h, _)| h)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A loaded config plus the ability to swap in a newer one.
///
/// Readers call [`ConfigHandle::snapshot`], a single atomic load that allocates
/// nothing: a request in flight keeps the `Arc` it started with even if a
/// reload lands mid-request.
pub struct ConfigHandle {
    path: PathBuf,
    current: ArcSwap<Config>,
}

impl std::fmt::Debug for ConfigHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigHandle")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl ConfigHandle {
    /// Reads and parses `path`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref().to_path_buf();
        let cfg = read_and_parse(&path)?;
        Ok(Self {
            path,
            current: ArcSwap::from_pointee(cfg),
        })
    }

    /// The current configuration. Cheap enough to call per request.
    pub fn snapshot(&self) -> Arc<Config> {
        self.current.load_full()
    }

    /// The file this handle was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-reads and swaps in the file.
    ///
    /// On failure the previous snapshot stays in place and the error is
    /// returned: a half-saved config must not take a running proxy down. A file
    /// that would leave a provider with an empty key is refused for the same
    /// reason. Startup refuses that file too, and this closes the gap a reload
    /// would otherwise open.
    pub fn reload(&self) -> Result<(), ConfigError> {
        let cfg = read_and_parse(&self.path)?;
        refuse_empty_api_keys(&cfg)?;
        self.current.store(Arc::new(cfg));
        Ok(())
    }

    /// Watches the config file's directory and reloads on change.
    ///
    /// Watches the *directory* rather than the file: editors replace the file
    /// via rename, which silently invalidates an inode-bound watch. Returns a
    /// guard whose drop stops the watcher thread.
    pub fn watch(self: &Arc<Self>) -> Result<WatcherGuard, ConfigError> {
        let dir = self
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let watched = self.path.clone();

        let handle = Arc::clone(self);
        let mut debouncer = new_debouncer(
            RELOAD_DEBOUNCE,
            None,
            move |result: Result<Vec<DebouncedEvent>, Vec<notify::Error>>| {
                let Ok(events) = result else {
                    warn!("config watcher error; keeping previous snapshot");
                    return;
                };
                if !events.iter().any(|e| e.paths.contains(&watched)) {
                    return;
                }
                match handle.reload() {
                    Ok(()) => warn!(path = %handle.path.display(), "config reloaded"),
                    Err(e) => error!(
                        path = %handle.path.display(), error = %e,
                        "config reload failed; keeping previous snapshot"
                    ),
                }
            },
        )
        .map_err(|e| ConfigError::Watch {
            path: dir.clone(),
            cause: e.to_string(),
        })?;

        debouncer
            .watcher()
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|e| ConfigError::Watch {
                path: dir,
                cause: e.to_string(),
            })?;

        Ok(WatcherGuard {
            _debouncer: debouncer,
        })
    }
}

/// Keeps a [`ConfigHandle::watch`] watcher alive; dropping it stops the thread.
pub struct WatcherGuard {
    _debouncer: Debouncer<RecommendedWatcher, FileIdMap>,
}

impl std::fmt::Debug for WatcherGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WatcherGuard")
    }
}

/// Refuses a config whose referenced key variables are empty. Only the names
/// are reported, never the values.
fn refuse_empty_api_keys(cfg: &Config) -> Result<(), ConfigError> {
    let empty = cfg.empty_api_keys();
    if empty.is_empty() {
        return Ok(());
    }
    Err(ConfigError::EmptyApiKeys {
        keys: empty.join(", "),
    })
}

fn read_and_parse(path: &Path) -> Result<Config, ConfigError> {
    let raw = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    Config::from_env(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
server:
  host: 127.0.0.1
  port: 20128

keys:
  openai: $AR_TEST_OPENAI_KEY
  anthropic: $AR_TEST_ANTHROPIC_KEY

providers:
  - id: openai
    key: openai
  - id: anthropic
    key: anthropic

combos:
  - id: default
    strategy: lkgp
    targets:
      - openai/gpt-5.4
      - anthropic/claude-sonnet-4-5
"#;

    /// One combo carrying a `compression:` block, so a test names only the part
    /// it is about.
    fn combo_yaml(compression: &str) -> String {
        format!(
            "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: priority\n    \
             targets: [openai/gpt-5.4]\n    {compression}\n"
        )
    }

    fn stub_lookup(name: &str) -> Result<Option<String>, String> {
        Ok(Some(format!("secret-for-{name}")))
    }

    /// A file-declared provider, resolved without any network or rebuild.
    const CUSTOM: &str = r#"
keys:
  local: $AR_TEST_LOCAL_KEY

custom_providers:
  - id: local-gateway
    protocol: openai-compatible
    base_url: https://api.example.invalid/v1
    key_ref: local

combos:
  - id: default
    strategy: priority
    targets:
      - local-gateway/some-model
"#;

    #[test]
    fn loads_sample_config_when_file_valid() {
        let cfg = Config::parse(SAMPLE, stub_lookup).unwrap();
        assert_eq!(cfg.combos.len(), 1);
    }

    #[test]
    fn parses_model_scoped_openai_chat_capabilities() {
        let yaml = "provider_settings:\n  nvidia:\n    request_capabilities:\n      minimax/model-v1:\n        omit_optional_parameters: [temperature, top_p]\n        supports_tool_calls: true\n        supports_parallel_tool_calls: false\n        supported_roles: [system, developer, user, assistant, tool]\n";
        let cfg = Config::parse(yaml, stub_lookup).expect("typed capability row");
        let row = &cfg.provider_settings["nvidia"].request_capabilities["minimax/model-v1"];
        assert_eq!(row.omit_optional_parameters.len(), 2);
        assert_eq!(row.supports_tool_calls, Some(true));
        assert_eq!(row.supports_parallel_tool_calls, Some(false));
        assert_eq!(
            row.supported_roles
                .as_ref()
                .map(std::collections::BTreeSet::len),
            Some(5)
        );
    }

    #[test]
    fn rejects_unknown_openai_parameter_capability_names() {
        let yaml = "provider_settings:\n  nvidia:\n    request_capabilities:\n      minimax/model-v1:\n        omit_optional_parameters: [max_completion_tokens]\n";
        let err = Config::parse(yaml, stub_lookup).expect_err("unknown parameter rejected");
        assert!(matches!(err, ConfigError::Yaml { .. }), "got: {err:?}");
    }

    #[test]
    fn parses_a_reasoning_omission_as_an_optional_parameter() {
        // A provider that rejects `reasoning` outright fails the whole request,
        // so the omission has to be declarable the same way `temperature` is.
        let yaml = "provider_settings:\n  nvidia:\n    request_capabilities:\n      minimaxai/minimax-m3.1-flash:\n        omit_optional_parameters: [reasoning]\n";
        let cfg = Config::parse(yaml, stub_lookup).expect("a typed capability row");
        let row =
            &cfg.provider_settings["nvidia"].request_capabilities["minimaxai/minimax-m3.1-flash"];
        assert!(
            row.omit_optional_parameters
                .contains(&OpenAiOptionalParameter::Reasoning),
            "the omission is declared: {row:?}"
        );
    }

    #[test]
    fn rejects_an_empty_model_id_in_request_capabilities() {
        let yaml = "provider_settings:\n  nvidia:\n    request_capabilities:\n      \"\": {}\n";
        let err = Config::parse(yaml, stub_lookup).expect_err("empty model rejected");
        assert!(
            matches!(err, ConfigError::EmptyCapabilityModel { .. }),
            "got: {err:?}"
        );
    }

    #[test]
    fn parses_a_provider_stream_start_timeout() {
        let yaml = "provider_settings:\n  nvidia:\n    stream_start_timeout_secs: 600\n";
        let cfg = Config::parse(yaml, stub_lookup).expect("stream start timeout parses");
        assert_eq!(
            cfg.provider_settings["nvidia"].stream_start_timeout_secs(),
            Some(600)
        );
    }

    #[test]
    fn omits_a_provider_stream_start_timeout_when_not_written() {
        let yaml = "provider_settings:\n  nvidia:\n    excluded_models: [z-ai/*]\n";
        let cfg = Config::parse(yaml, stub_lookup).expect("settings parse");
        assert_eq!(
            cfg.provider_settings["nvidia"].stream_start_timeout_secs(),
            None
        );
    }

    #[test]
    fn rejects_a_zero_provider_stream_start_timeout() {
        let yaml = "provider_settings:\n  nvidia:\n    stream_start_timeout_secs: 0\n";
        let err = Config::parse(yaml, stub_lookup).expect_err("zero rejected");
        assert!(
            matches!(err, ConfigError::BadStreamStartTimeout { .. }),
            "got: {err:?}"
        );
    }

    #[test]
    fn parses_limits_and_resolves_per_key() {
        let yaml = "limits:\n  default:\n    rpm: 60\n  keys:\n    prod:\n      rpm: 600\n      usd_micros: 5000000\n      refuse_unpriced: true\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.limits.default.rpm, Some(60));
        let prod = cfg.limits.for_key("prod");
        assert_eq!(prod.rpm, Some(600));
        assert_eq!(prod.usd_micros, Some(5_000_000));
        assert!(prod.refuse_unpriced);
        // A key without its own row gets the default's ceiling, which is
        // what that row is for.
        assert_eq!(cfg.limits.for_key("other").rpm, Some(60));
    }

    #[test]
    fn for_request_should_skip_a_scoped_row_when_another_model_is_asked() {
        let yaml = "limits:\n  keys:\n    prod:\n      tokens: 100\n      model: jev\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert!(cfg.limits.for_request("prod", "other").is_empty());
    }

    #[test]
    fn for_request_should_apply_a_scoped_row_when_its_model_is_asked() {
        let yaml = "limits:\n  keys:\n    prod:\n      tokens: 100\n      model: jev\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.limits.for_request("prod", "jev").tokens, Some(100));
    }

    #[test]
    fn for_request_should_fall_back_to_default_when_the_key_row_is_scoped_away() {
        let yaml = "limits:\n  default:\n    tokens: 7\n  keys:\n    prod:\n      tokens: 100\n      model: jev\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.limits.for_request("prod", "other").tokens, Some(7));
    }

    #[test]
    fn a_zero_ceiling_is_refused_at_parse() {
        // `rpm: 0` means "no requests ever" to an operator and "refill from
        // empty forever" to a token bucket — the one value where the two
        // readings cannot be told apart, so parse refuses it.
        let yaml = "limits:\n  default:\n    rpm: 0\n";
        let err = Config::parse(yaml, stub_lookup).unwrap_err();
        assert!(matches!(err, ConfigError::ZeroLimit { .. }), "got: {err:?}");
    }

    #[test]
    fn a_zero_per_target_ceiling_is_refused_at_parse() {
        // The same ambiguity, one arm down: `0` reads as "unlimited" to the
        // engine and as "that model may never be used" to the operator.
        let yaml = "limits:\n  default:\n    model_tokens:\n      \"p/m\": 0\n";
        let err = Config::parse(yaml, stub_lookup).unwrap_err();
        assert!(matches!(err, ConfigError::ZeroLimit { .. }), "got: {err:?}");
    }

    #[test]
    fn a_per_target_ceiling_parses_and_reads_back() {
        let yaml =
            "limits:\n  default:\n    model_tokens:\n      \"p/m\": 1000\n      \"q/m2\": 20\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.limits.default.model_tokens.get("p/m"), Some(&1_000));
        assert_eq!(cfg.limits.default.model_tokens.get("q/m2"), Some(&20));
        assert!(
            !cfg.limits.default.is_empty(),
            "a row with only per-target ceilings is not empty"
        );
    }

    #[test]
    fn a_spend_window_parses_into_a_duration() {
        let yaml = "limits:\n  default:\n    spend_window: 24h\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(
            cfg.limits.default.spend_window(),
            Some(Duration::from_secs(24 * 3_600))
        );
    }

    #[test]
    fn an_unreadable_spend_window_is_refused_at_parse() {
        // A window the engine cannot read would silently mean "cumulative",
        // and the operator would believe they had a rate ceiling.
        let yaml = "limits:\n  default:\n    spend_window: soon\n";
        let err = Config::parse(yaml, stub_lookup).unwrap_err();
        assert!(
            matches!(err, ConfigError::BadLimitWindow { .. }),
            "got: {err:?}"
        );
    }

    #[test]
    fn a_zero_spend_window_is_refused_at_parse() {
        // A zero-length window would make every request over budget, which
        // reads as "never" to nobody.
        let yaml = "limits:\n  default:\n    spend_window: 0h\n";
        let err = Config::parse(yaml, stub_lookup).unwrap_err();
        assert!(
            matches!(err, ConfigError::BadLimitWindow { .. }),
            "got: {err:?}"
        );
    }

    #[test]
    fn a_window_reads_every_shorthand() {
        assert_eq!(parse_window("30m"), Some(Duration::from_secs(1_800)));
        assert_eq!(parse_window("7d"), Some(Duration::from_secs(604_800)));
        assert_eq!(parse_window("90s"), Some(Duration::from_secs(90)));
        assert_eq!(
            parse_window("3600"),
            Some(Duration::from_secs(3_600)),
            "a bare number is seconds"
        );
    }

    #[test]
    fn an_absent_limits_block_limits_nothing() {
        let cfg = Config::parse("keys:\n  k: v\n", stub_lookup).unwrap();
        assert!(cfg.limits.is_empty());
        assert!(cfg.limits.for_key("anyone").is_empty());
    }

    #[test]
    fn limits_round_trip_through_serialization() {
        let yaml = "limits:\n  default:\n    rpm: 5\n    refuse_unpriced: true\n  keys:\n    k:\n      tokens: 100\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        let again = serde_yaml::to_string(&cfg.limits).unwrap();
        let re: Limits = serde_yaml::from_str(&again).unwrap();
        assert_eq!(re, cfg.limits);
    }

    #[test]
    fn expands_dollar_var_before_parsing() {
        let cfg = Config::parse(SAMPLE, stub_lookup).unwrap();
        assert_eq!(
            cfg.key("openai").map(Secret::expose),
            Some("secret-for-AR_TEST_OPENAI_KEY")
        );
    }

    #[test]
    fn keeps_a_secret_with_yaml_syntax_as_one_value() {
        // Before the fix, ` #` in the value ended the scalar and dropped the rest.
        let yaml =
            "keys:\n  openai: $AR_TEST_OPENAI_KEY\nproviders:\n  - id: openai\n    key: openai\n";
        let lookup = |name: &str| {
            Ok(Some(if name == "AR_TEST_OPENAI_KEY" {
                "abc # tail: x".to_owned()
            } else {
                String::new()
            }))
        };
        let cfg = Config::parse(yaml, lookup).unwrap();
        assert_eq!(cfg.key("openai").map(Secret::expose), Some("abc # tail: x"));
    }

    #[test]
    fn lists_an_api_key_whose_variable_is_empty() {
        // K5: the provider would go upstream with no credential. Loading still succeeds.
        let yaml =
            "keys:\n  openai: $AR_TEST_EMPTY_KEY\nproviders:\n  - id: openai\n    key: openai\n";
        let cfg = Config::parse(yaml, |_| Ok(Some(String::new()))).unwrap();
        assert_eq!(cfg.empty_api_keys(), ["openai"]);
    }

    #[test]
    fn refuses_a_reload_whose_provider_key_is_empty() {
        // K5 on reload: the previous snapshot must keep serving instead.
        let yaml =
            "keys:\n  openai: $AR_TEST_EMPTY_KEY\nproviders:\n  - id: openai\n    key: openai\n";
        let cfg = Config::parse(yaml, |_| Ok(Some(String::new()))).unwrap();
        assert!(matches!(
            refuse_empty_api_keys(&cfg),
            Err(ConfigError::EmptyApiKeys { ref keys }) if keys == "openai"
        ));
    }

    #[test]
    fn accepts_a_reload_with_every_provider_key_set() {
        let yaml =
            "keys:\n  openai: $AR_TEST_SET_KEY\nproviders:\n  - id: openai\n    key: openai\n";
        let cfg = Config::parse(yaml, |_| Ok(Some("sk-live".to_owned()))).unwrap();
        assert!(refuse_empty_api_keys(&cfg).is_ok());
    }

    #[test]
    fn leaves_an_empty_key_no_provider_uses_out_of_the_list() {
        // An empty OAuth access row is a first login, not a missing credential.
        let yaml = "keys:\n  access: $AR_TEST_EMPTY_KEY\n";
        let cfg = Config::parse(yaml, |_| Ok(Some(String::new()))).unwrap();
        assert!(cfg.empty_api_keys().is_empty());
    }

    #[test]
    fn keeps_a_literal_empty_key_as_a_keyless_provider() {
        // The file says the key is empty on purpose, so it is not a missing variable.
        let yaml = "keys:\n  free: \"\"\nproviders:\n  - id: free\n    key: free\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.key("free").map(Secret::expose), Some(""));
    }

    #[test]
    fn rejects_provider_when_key_undeclared() {
        let yaml = "providers:\n  - id: openai\n    key: nope\n";
        assert!(matches!(
            Config::parse(yaml, stub_lookup),
            Err(ConfigError::UnknownKey { .. })
        ));
    }

    #[test]
    fn keeps_pool_as_a_separate_bench_when_declared() {
        // The whole F-HIGH-2 shape: 2 targets, more candidates. Targets and pool
        // are read as different lists, never merged.
        let yaml = "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: priority\n    targets: [openai/gpt-5.4, openai/gpt-5.4-nano]\n    pool: [groq/llama-3.3-70b]\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.combos[0].pool, ["groq/llama-3.3-70b"]);
    }

    #[test]
    fn defaults_pool_to_empty_when_absent() {
        // Every config written before the field existed must load unchanged.
        assert!(
            Config::parse(SAMPLE, stub_lookup).unwrap().combos[0]
                .pool
                .is_empty()
        );
    }

    #[test]
    fn redacts_secret_when_debug_formatted() {
        assert_eq!(format!("{:?}", Secret::new("sk-live-1234")), "Secret(***)");
    }

    /// Every name `ar-route::Strategy::parse` claims, so a rename there fails
    /// here instead of silently routing under [`Strategy::Deferred`]. The
    /// reference's aliases (`usage`, `context`, `weekly-reset`,
    /// `reset-window-order`) are deliberately absent: they resolve to names
    /// already in this list, and [`Strategy::parse`] pins each of them to its
    /// canonical spelling in `ar-route`'s own tests.
    const ROUTE_STRATEGIES: [&str; 22] = [
        "priority",
        "round-robin",
        "cost-optimized",
        "lkgp",
        "weighted",
        "fill-first",
        "p2c",
        "least-used",
        "random",
        "strict-random",
        "headroom",
        "reset-window",
        "reset-aware",
        "quota-weighted",
        "quota-share",
        "quota-share-fair",
        "expiry-first",
        "context-relay",
        "context-optimized",
        "cache-optimized",
        "fusion",
        "pipeline",
    ];

    #[test]
    fn parses_every_route_strategy_name() {
        for name in ROUTE_STRATEGIES {
            assert!(Strategy::parse(name).is_routable(), "{name}");
        }
        assert_eq!(ROUTE_STRATEGIES.len(), 22);
    }

    /// The alias arms in *this* parser have to agree with `ar-route`'s, or a
    /// config that loads resolves to one strategy and the router dispatches
    /// another. Equality with the canonical spelling is the proof: a deferred
    /// alias could not equal a routable canonical name.
    #[test]
    fn parses_the_reference_aliases_to_their_own_strategy() {
        for (alias, canonical) in [
            ("usage", "least-used"),
            ("context", "context-optimized"),
            ("weekly-reset", "reset-window"),
            ("reset-window-order", "reset-window"),
        ] {
            assert_eq!(
                Strategy::parse(alias),
                Strategy::parse(canonical),
                "{alias} must resolve to {canonical}"
            );
        }
    }

    #[test]
    fn parses_auto_family_as_auto() {
        assert_eq!(Strategy::parse("auto"), Strategy::Auto("auto".to_owned()));
        assert_eq!(
            Strategy::parse("auto/quality"),
            Strategy::Auto("auto/quality".to_owned())
        );
    }

    #[test]
    fn parses_unknown_name_as_deferred_rather_than_failing() {
        assert_eq!(
            Strategy::parse("totally-new"),
            Strategy::Deferred("totally-new".to_owned())
        );
        assert!(!Strategy::parse("totally-new").is_routable());
    }

    #[test]
    fn round_trips_original_four_names_byte_identically() {
        for name in ["priority", "round-robin", "cost-optimized", "lkgp"] {
            let yaml = format!(
                "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: {name}\n    targets: [openai/gpt-5.4]\n"
            );
            let cfg = Config::parse(&yaml, |_| Ok(Some("v".to_owned()))).unwrap();
            let out = serde_yaml::to_string(&cfg).unwrap();
            assert!(out.contains(&format!("strategy: {name}")), "{out}");
        }
    }

    #[test]
    fn round_trips_carried_spelling_for_auto_and_deferred() {
        for name in ["auto/quality", "brand-new-strategy"] {
            let yaml = format!(
                "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: {name}\n    targets: [openai/gpt-5.4]\n"
            );
            let cfg = Config::parse(&yaml, |_| Ok(Some("v".to_owned()))).unwrap();
            let out = serde_yaml::to_string(&cfg).unwrap();
            assert!(out.contains(&format!("strategy: {name}")), "{out}");
        }
    }

    #[test]
    fn loads_combo_when_strategy_is_new_name() {
        let yaml = "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: quota-share-fair\n    targets: [openai/gpt-5.4]\n";
        let cfg = Config::parse(yaml, |_| Ok(Some("v".to_owned()))).unwrap();
        assert_eq!(cfg.combos[0].strategy, Strategy::QuotaShareFair);
    }

    #[test]
    fn loads_quota_weighted_as_its_own_strategy_rather_than_degrading() {
        // The regression this pins: `ar-route` has carried `quota-weighted` since
        // it landed and this table did not, so a config naming it parsed fine and
        // then answered every request with a 501 that said "deferred" — the
        // operator's own spelling treated as a typo.
        let yaml = "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: quota-weighted\n    targets: [openai/gpt-5.4]\n";
        let cfg =
            Config::parse(yaml, stub_lookup).expect("quota-weighted is a strategy this build has");
        assert_eq!(cfg.combos[0].strategy, Strategy::QuotaWeighted);
        assert!(cfg.combos[0].strategy.is_routable());
        assert_eq!(cfg.combos[0].strategy.as_str(), "quota-weighted");
    }

    #[test]
    fn keeps_a_bare_string_target_list_exactly_as_written() {
        // Every config written before the map form existed. No weight is
        // invented for any of them, and the strings come back byte for byte.
        let yaml = "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: weighted\n    targets: [openai/gpt-5.4, groq/llama-3.3-70b]\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        let combo = &cfg.combos[0];
        assert_eq!(combo.targets, ["openai/gpt-5.4", "groq/llama-3.3-70b"]);
        assert!(combo.weights.is_empty(), "a bare list declares no weights");
        for target in &combo.targets {
            assert_eq!(
                combo.weight_of(target),
                1,
                "{target} keeps the default share"
            );
        }
    }

    #[test]
    fn reads_a_weight_off_the_map_form_of_a_target() {
        let yaml = concat!(
            "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: weighted\n    targets:\n",
            "      - openai/gpt-5.4\n      - { target: groq/llama-3.3-70b, weight: 7 }\n",
        );
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        let combo = &cfg.combos[0];
        assert_eq!(combo.targets, ["openai/gpt-5.4", "groq/llama-3.3-70b"]);
        assert_eq!(combo.weight_of("groq/llama-3.3-70b"), 7);
        assert_eq!(
            combo.weight_of("openai/gpt-5.4"),
            1,
            "the bare one declared nothing"
        );
    }

    #[test]
    fn round_trips_a_declared_target_weight_through_serialisation() {
        // The map form is a schema, not a one-way import: serialising a combo
        // that named a weight and reading it back must not lose it.
        let yaml = concat!(
            "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: weighted\n    targets:\n",
            "      - { target: groq/llama-3.3-70b, weight: 4 }\n",
        );
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        let out = serde_yaml::to_string(&cfg).expect("serialises");
        let back = Config::parse(&out, stub_lookup).expect("and reads back");
        assert_eq!(back.combos[0].weight_of("groq/llama-3.3-70b"), 4);
    }

    #[test]
    fn clamps_a_zero_weight_to_the_share_the_router_would_see() {
        // `Candidate::with_weight` already treats 0 as 1; doing it here means the
        // number an operator reads back is the number that routes.
        let yaml = concat!(
            "keys:\n  k: v\ncombos:\n  - id: c\n    strategy: weighted\n    targets:\n",
            "      - { target: groq/llama-3.3-70b, weight: 0 }\n",
        );
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.combos[0].weight_of("groq/llama-3.3-70b"), 1);
    }

    const OAUTH_YAML: &str = concat!(
        "keys:\n  codex: $CODEX_ACCESS\nproviders:\n  - id: codex\n    key: codex\n",
        "oauth:\n  - provider: codex\n    refresh_key: codex_refresh\n",
        "    token_url: https://auth.example.invalid/token\n    expires_at: 1800000000\n",
    );

    #[test]
    fn reads_an_oauth_session_by_provider_id() {
        let cfg = Config::parse(OAUTH_YAML, |name| Ok(Some(format!("synthetic-{name}")))).unwrap();
        assert_eq!(
            cfg.oauth_for("codex").map(|s| s.provider.as_str()),
            Some("codex")
        );
    }

    #[test]
    fn reports_no_oauth_session_for_an_undeclared_provider() {
        let cfg = Config::parse(OAUTH_YAML, |name| Ok(Some(format!("synthetic-{name}")))).unwrap();
        assert!(cfg.oauth_for("cline").is_none());
    }

    #[test]
    fn reads_a_token_endpoint_and_an_expiry() {
        let cfg = Config::parse(OAUTH_YAML, |name| Ok(Some(format!("synthetic-{name}")))).unwrap();
        let session = cfg.oauth_for("codex").expect("the session");
        assert_eq!(
            session.token_url.as_deref(),
            Some("https://auth.example.invalid/token")
        );
        assert_eq!(session.expires_at, Some(1_800_000_000));
    }

    /// A browser-login session: every placement key present at once, so one
    /// parse proves the whole block is reachable and still secret-free.
    const BROWSER_LOGIN_YAML: &str = concat!(
        "keys:\n  codex: $CODEX_ACCESS\nproviders:\n  - id: codex\n    key: codex\n",
        "oauth:\n  - provider: codex\n    refresh_key: codex_refresh\n",
        "    token_url: https://auth.example.invalid/token\n",
        "    client_id: public-client\n",
        "    authorization_url: https://auth.example.invalid/authorize\n",
        "    redirect_uri: http://127.0.0.1:1455/callback\n",
        "    client_secret_key: codex_client_secret\n",
        "    scope: openid\n    expires_at: 1800000000\n",
    );

    /// A session with only the refresh half, as every config written before
    /// browser login existed looks.
    const OAUTH_REFRESH_ONLY_YAML: &str = concat!(
        "keys:\n  codex: $CODEX_ACCESS\nproviders:\n  - id: codex\n    key: codex\n",
        "oauth:\n  - provider: codex\n    refresh_key: codex_refresh\n",
        "    token_url: https://auth.example.invalid/token\n",
    );

    fn browser_login_cfg() -> Config {
        Config::parse(BROWSER_LOGIN_YAML, |name| {
            Ok(Some(format!("synthetic-{name}")))
        })
        .expect("the browser-login block must load")
    }

    #[test]
    fn reads_the_browser_login_placement_keys_when_declared() {
        let session = browser_login_cfg()
            .oauth_for("codex")
            .expect("the session")
            .clone();
        assert_eq!(
            session.authorization_url.as_deref(),
            Some("https://auth.example.invalid/authorize"),
        );
        assert_eq!(
            session.redirect_uri.as_deref(),
            Some("http://127.0.0.1:1455/callback"),
        );
        assert_eq!(
            session.client_secret_key.as_deref(),
            Some("codex_client_secret"),
        );
    }

    #[test]
    fn defaults_the_browser_login_keys_when_absent() {
        let cfg = Config::parse(OAUTH_REFRESH_ONLY_YAML, |name| {
            Ok(Some(format!("synthetic-{name}")))
        })
        .expect("a refresh-only block must still load");
        let session = cfg.oauth_for("codex").expect("the session");
        assert_eq!(session.authorization_url, None);
        assert_eq!(session.redirect_uri, None);
        assert_eq!(session.client_secret_key, None);
    }

    #[test]
    fn rejects_an_authorization_url_when_it_is_not_http() {
        let yaml = BROWSER_LOGIN_YAML.replace(
            "https://auth.example.invalid/authorize",
            "ftp://auth.example.invalid/authorize",
        );
        assert!(matches!(
            Config::parse(&yaml, |name| Ok(Some(format!("synthetic-{name}")))),
            Err(ConfigError::BadOAuthUrl { .. }),
        ));
    }

    #[test]
    fn rejects_an_authorization_url_when_it_carries_whitespace() {
        let yaml = BROWSER_LOGIN_YAML.replace(
            "https://auth.example.invalid/authorize",
            "https://auth.example.invalid/ authorize",
        );
        assert!(matches!(
            Config::parse(&yaml, |name| Ok(Some(format!("synthetic-{name}")))),
            Err(ConfigError::BadOAuthUrl { .. }),
        ));
    }

    #[test]
    fn rejects_a_remote_redirect_uri_when_it_is_plain_http() {
        let yaml = BROWSER_LOGIN_YAML.replace(
            "http://127.0.0.1:1455/callback",
            "http://callbacks.example/callback",
        );
        assert!(matches!(
            Config::parse(&yaml, |name| Ok(Some(format!("synthetic-{name}")))),
            Err(ConfigError::BadOAuthUrl { .. }),
        ));
    }

    #[test]
    fn accepts_a_remote_redirect_uri_when_it_is_https() {
        let yaml = BROWSER_LOGIN_YAML.replace(
            "http://127.0.0.1:1455/callback",
            "https://ar.example/callback",
        );
        assert!(
            Config::parse(&yaml, |name| Ok(Some(format!("synthetic-{name}")))).is_ok(),
            "https needs no loopback exemption"
        );
    }

    #[test]
    fn accepts_a_loopback_redirect_uri_when_it_is_plain_http() {
        let cfg = browser_login_cfg();
        assert_eq!(
            cfg.oauth_for("codex")
                .and_then(|s| s.redirect_uri.as_deref()),
            Some("http://127.0.0.1:1455/callback"),
        );
    }

    #[test]
    fn keeps_the_browser_login_block_free_of_any_credential() {
        // Same property as `stores_no_token_in_the_oauth_block`, widened: a
        // client_secret is a *name* here too, or printing this block leaks.
        let cfg = browser_login_cfg();
        let rendered = serde_yaml::to_string(&cfg.oauth).expect("serialises");
        assert!(!rendered.contains("synthetic-"), "names only: {rendered}");
    }

    #[test]
    fn parses_a_config_with_no_oauth_block() {
        let cfg = Config::parse(SAMPLE, stub_lookup).unwrap();
        assert!(
            cfg.oauth.is_empty(),
            "omission is not-oauth, exactly like compression"
        );
    }

    #[test]
    fn stores_no_token_in_the_oauth_block() {
        // The property the block exists for: a committed config.yaml cannot leak
        // a credential through it, because it has no field to put one in.
        let cfg = Config::parse(OAUTH_YAML, |name| Ok(Some(format!("synthetic-{name}")))).unwrap();
        let rendered = serde_yaml::to_string(&cfg.oauth).expect("serialises");
        assert!(!rendered.contains("synthetic-"), "names only: {rendered}");
    }

    #[test]
    fn loads_a_custom_provider_when_declared() {
        let cfg = Config::parse(CUSTOM, stub_lookup).unwrap();
        assert_eq!(cfg.custom_providers[0].id, "local-gateway");
    }

    #[test]
    fn a_provider_may_name_extra_credentials_in_try_order() {
        let yaml = "keys:\n  a: v\n  b: v\n  c: v\nproviders:\n  - id: openai\n    key: a\n    keys: [b, c]\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.providers[0].key_refs(), vec!["a", "b", "c"]);
        assert_eq!(cfg.key_names("openai").unwrap(), vec!["a", "b", "c"]);
    }

    #[test]
    fn a_provider_without_extras_is_its_single_key() {
        let yaml = "keys:\n  a: v\nproviders:\n  - id: openai\n    key: a\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.providers[0].key_refs(), vec!["a"]);
        assert!(
            cfg.providers[0].keys.is_none(),
            "the extras stay absent, not empty"
        );
    }

    #[test]
    fn duplicate_extra_credentials_collapse() {
        let yaml =
            "keys:\n  a: v\n  b: v\nproviders:\n  - id: openai\n    key: a\n    keys: [b, a]\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(
            cfg.providers[0].key_refs(),
            vec!["a", "b"],
            "one name cools once"
        );
    }

    #[test]
    fn extra_credentials_round_trip_through_serialization() {
        let yaml = "keys:\n  a: v\n  b: v\nproviders:\n  - id: openai\n    key: a\n    keys: [b]\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        let rendered = serde_yaml::to_string(&cfg).unwrap();
        let again = Config::parse(&rendered, stub_lookup).unwrap();
        assert_eq!(again.providers[0].key_refs(), vec!["a", "b"]);
    }

    #[test]
    fn resolves_a_custom_providers_credential_through_its_key_ref() {
        let cfg = Config::parse(CUSTOM, stub_lookup).unwrap();
        assert_eq!(cfg.key_name("local-gateway"), Some("local"));
        assert_eq!(
            cfg.key(cfg.key_name("local-gateway").unwrap_or_default())
                .map(Secret::expose),
            Some("secret-for-AR_TEST_LOCAL_KEY")
        );
    }

    #[test]
    fn rejects_a_custom_provider_when_its_key_ref_is_undeclared() {
        let yaml = "keys:\n  k: v\ncustom_providers:\n  - id: mine\n    protocol: openai-compatible\n    base_url: https://api.example.invalid/v1\n    key_ref: nope\n";
        assert!(matches!(
            Config::parse(yaml, stub_lookup),
            Err(ConfigError::UnknownKey { .. })
        ));
    }

    #[test]
    fn parses_anthropic_compatible_when_a_custom_provider_declares_it() {
        let yaml = "keys:\n  k: v\ncustom_providers:\n  - id: mine\n    protocol: anthropic-compatible\n    base_url: https://api.example.invalid\n    key_ref: k\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(
            cfg.custom_providers[0].protocol,
            ar_registry::Protocol::AnthropicCompatible
        );
    }

    #[test]
    fn parses_optional_headers_when_a_custom_provider_declares_them() {
        let yaml = "keys:\n  k: v\ncustom_providers:\n  - id: mine\n    protocol: openai-compatible\n    base_url: https://api.example.invalid\n    key_ref: k\n    headers:\n      x-api-key: v\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(
            cfg.custom_providers[0]
                .headers
                .get("x-api-key")
                .map(String::as_str),
            Some("v")
        );
    }

    #[test]
    fn parses_an_endpoint_when_a_custom_provider_declares_one() {
        // The decisions shape: a provider whose dialect is OpenAI-shaped but
        // whose path is not the chat collection. Without the field there is
        // no spelling for it at all.
        let yaml = "keys:\n  k: v\ncustom_providers:\n  - id: or-decisions\n    protocol: openai-compatible\n    base_url: https://openrouter.ai\n    endpoint: /api/alpha/decisions\n    key_ref: k\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(
            cfg.custom_providers[0].endpoint.as_deref(),
            Some("/api/alpha/decisions")
        );
    }

    #[test]
    fn omits_the_endpoint_when_a_custom_provider_declares_none() {
        let yaml = "keys:\n  k: v\ncustom_providers:\n  - id: mine\n    protocol: openai-compatible\n    base_url: https://api.example.invalid/v1\n    key_ref: k\n";
        let cfg = Config::parse(yaml, stub_lookup).unwrap();
        assert_eq!(cfg.custom_providers[0].endpoint, None);
    }

    #[test]
    fn round_trips_a_custom_provider_when_serialised_back() {
        let cfg = Config::parse(CUSTOM, stub_lookup).unwrap();
        let out = serde_yaml::to_string(&cfg).unwrap();
        assert!(out.contains("protocol: openai-compatible"), "{out}");
        assert!(out.contains("key_ref: local"), "{out}");
    }

    /// A combo with no `compression:` block is uncompressed, not an error — the
    /// omission has to keep meaning what it meant before the field existed.
    #[test]
    fn reads_a_combo_as_uncompressed_when_no_block_is_present() {
        let cfg = Config::parse(SAMPLE, stub_lookup).unwrap();
        assert_eq!(cfg.combos[0].compression, None);
    }

    #[test]
    fn defaults_the_level_to_the_engine_when_only_the_engine_is_named() {
        let cfg = Config::parse(&combo_yaml("compression: { engine: rtk }"), stub_lookup).unwrap();
        assert_eq!(
            cfg.combos[0].compression.map(Compression::step),
            Some(Step::new(Engine::Rtk))
        );
    }

    /// Every pair the catalog says is legal must load. This is the pin that keeps
    /// `Engine::levels` from naming a level the config parser then refuses.
    #[test]
    fn resolves_every_level_its_own_engine_offers() {
        for engine in [Engine::Lite, Engine::Rtk, Engine::Caveman] {
            for level in engine.levels() {
                let yaml = combo_yaml(&format!(
                    "compression: {{ engine: {}, intensity: {} }}",
                    engine.as_str(),
                    level.as_str()
                ));
                let cfg = Config::parse(&yaml, stub_lookup)
                    .unwrap_or_else(|e| panic!("{engine}@{level} must load: {e}"));
                assert_eq!(
                    cfg.combos[0].compression,
                    Some(Compression {
                        engine,
                        level: Some(*level)
                    }),
                    "{engine}@{level}"
                );
            }
        }
    }

    #[test]
    fn refuses_a_combo_when_the_engine_is_not_in_the_catalog() {
        let err = Config::parse(
            &combo_yaml("compression: { engine: omniglyph }"),
            stub_lookup,
        )
        .expect_err("an unwired engine id must not load");
        assert!(matches!(err, ConfigError::Yaml { .. }), "{err}");
    }

    /// The mispair the audit names: the reference accepts a combo override whose
    /// mode the engine does not have and ignores it, so the operator believes a
    /// dial is engaged. Here it is a load error instead.
    #[test]
    fn refuses_a_combo_when_an_intensity_crosses_engines() {
        let err = Config::parse(
            &combo_yaml("compression: { engine: rtk, intensity: ultra }"),
            stub_lookup,
        )
        .expect_err("a caveman level on rtk must not load");
        assert!(matches!(err, ConfigError::Yaml { .. }), "{err}");
    }

    #[test]
    fn refuses_a_combo_when_a_fixed_engine_is_given_an_intensity() {
        assert!(
            Config::parse(
                &combo_yaml("compression: { engine: lite, intensity: standard }"),
                stub_lookup
            )
            .is_err(),
            "lite has no dial, so an intensity on it is a mistake, not a no-op"
        );
    }

    #[test]
    fn round_trips_a_compression_block_byte_identically() {
        let cfg = Config::parse(
            &combo_yaml("compression: { engine: caveman, intensity: lite }"),
            stub_lookup,
        )
        .unwrap();
        let out = serde_yaml::to_string(&cfg).unwrap();
        assert!(out.contains("engine: caveman"), "{out}");
        assert!(out.contains("intensity: lite"), "{out}");
    }

    /// The mirror template is the file most likely to rot: it is copied, not
    /// compiled, so nothing else would notice it naming a level the schema
    /// stopped accepting. `include_str!` keeps the pin honest about the path.
    #[test]
    fn parses_the_omni_mirror_when_read_from_this_repo() {
        let cfg = Config::parse(
            include_str!("../../../config.omni-mirror.yaml"),
            stub_lookup,
        )
        .expect("the mirror template must load");
        assert_eq!(cfg.combos.len(), 3);
    }

    /// All three live OmniRoute combos run `compressionMode: lite`. The mirror
    /// has to say so, or "mirrors the live combos 1:1" is not true.
    #[test]
    fn gives_every_mirrored_combo_the_live_lite_engine() {
        let cfg = Config::parse(
            include_str!("../../../config.omni-mirror.yaml"),
            stub_lookup,
        )
        .expect("the mirror template must load");
        let engines: Vec<Option<Engine>> = cfg
            .combos
            .iter()
            .map(|c| c.compression.map(|k| k.engine))
            .collect();
        assert_eq!(engines, [Some(Engine::Lite); 3]);
    }

    /// A free-tier block with no `keys:` row, which is the whole point: there is
    /// no account, so there is nothing to declare a name for.
    const ANON: &str = concat!(
        "keys: {}\n",
        "providers:\n  - id: kilocode\n    key: kilocode\n",
        "oauth:\n  - provider: kilocode\n    anonymous: true\n",
        "    anonymous_editor: artificial-route\n",
    );

    fn anon_cfg() -> Config {
        Config::parse(ANON, stub_lookup).expect("the anonymous fixture parses")
    }

    #[test]
    fn defaults_anonymous_to_false_when_the_block_omits_it() {
        let cfg = Config::parse(
            "keys:\n  grok: $G\nproviders:\n  - id: grok-cli\n    key: grok\noauth:\n  - provider: grok-cli\n",
            stub_lookup,
        )
        .expect("parses");
        assert!(!cfg.oauth_for("grok-cli").expect("declared").anonymous);
    }

    #[test]
    fn loads_an_anonymous_session_with_no_key_row_declared() {
        // The mechanism's whole promise: an install with no account needs no
        // `keys:` entry, and requiring one would exclude exactly that install.
        assert!(!anon_cfg().oauth.iter().any(|s| s.refresh_key.is_some()));
    }

    #[test]
    fn refuses_an_anonymous_session_that_declares_a_refresh_row() {
        let yaml = ANON.replace(
            "    anonymous_editor: artificial-route",
            "    anonymous_editor: artificial-route\n    refresh_key: kilocode_refresh",
        );
        let err = Config::parse(&yaml, stub_lookup).expect_err("no account to refresh");
        assert!(err.to_string().contains("holds no account"), "{err}");
    }

    #[test]
    fn refuses_an_anonymous_session_with_no_editor_name() {
        let yaml = ANON.replace("    anonymous_editor: artificial-route\n", "");
        let err = Config::parse(&yaml, stub_lookup).expect_err("the gateway needs the header");
        assert!(err.to_string().contains("anonymous_editor"), "{err}");
    }

    #[test]
    fn refuses_an_anonymous_session_that_also_declares_an_authorize_endpoint() {
        let yaml = ANON.replace(
            "    anonymous: true\n",
            "    anonymous: true\n    authorization_url: https://auth.example.invalid/authorize\n",
        );
        let err = Config::parse(&yaml, stub_lookup).expect_err("no one consents on the free tier");
        assert!(err.to_string().contains("asks no one for consent"), "{err}");
    }

    #[test]
    fn refuses_a_device_login_that_declares_only_one_endpoint() {
        let yaml = concat!(
            "keys:\n  grok: $G\n",
            "providers:\n  - id: grok-cli\n    key: grok\n",
            "oauth:\n  - provider: grok-cli\n",
            "    device_auth_url: https://auth.example.invalid/device\n",
        );
        let err = Config::parse(yaml, stub_lookup).expect_err("nothing to poll");
        assert!(
            err.to_string()
                .contains("device_auth_url and device_poll_url"),
            "{err}"
        );
    }

    #[test]
    fn loads_a_device_login_when_both_endpoints_are_declared() {
        let yaml = concat!(
            "keys:\n  grok: $G\n",
            "providers:\n  - id: grok-cli\n    key: grok\n",
            "oauth:\n  - provider: grok-cli\n",
            "    device_auth_url: https://auth.example.invalid/device\n",
            "    device_poll_url: https://auth.example.invalid/poll\n",
        );
        let cfg = Config::parse(yaml, stub_lookup).expect("both halves are declared");
        assert!(
            cfg.oauth_for("grok-cli")
                .expect("declared")
                .device_poll_url
                .is_some()
        );
    }

    #[test]
    fn refuses_a_device_endpoint_that_is_not_an_http_url() {
        let yaml = concat!(
            "keys:\n  grok: $G\n",
            "providers:\n  - id: grok-cli\n    key: grok\n",
            "oauth:\n  - provider: grok-cli\n",
            "    device_auth_url: not-a-url\n",
            "    device_poll_url: https://auth.example.invalid/poll\n",
        );
        let err = Config::parse(yaml, stub_lookup).expect_err("an endpoint is never inferred");
        assert!(err.to_string().contains("device_auth_url"), "{err}");
    }

    /// A device block with `poll` as the poll URL, so a templating test varies one
    /// field rather than four.
    fn device_yaml(poll_url: &str) -> String {
        format!(
            concat!(
                "keys:\n  grok: $G\n",
                "providers:\n  - id: grok-cli\n    key: grok\n",
                "oauth:\n  - provider: grok-cli\n",
                "    device_auth_url: https://auth.example.invalid/codes\n",
                "    device_poll_url: {poll_url}\n",
            ),
            poll_url = poll_url
        )
    }

    #[test]
    fn loads_a_device_poll_url_carrying_the_code_placeholder() {
        // A provider that addresses the grant by path cannot be expressed by a flat
        // poll URL, so the placeholder has to be accepted rather than read as a
        // malformed URL — the request it builds is the operator's declaration.
        let cfg = Config::parse(
            &device_yaml("https://auth.example.invalid/poll/{code}"),
            stub_lookup,
        )
        .expect("a templated poll URL is a declared endpoint");
        assert_eq!(
            cfg.oauth_for("grok-cli")
                .expect("declared")
                .device_poll_url
                .as_deref(),
            Some("https://auth.example.invalid/poll/{code}"),
            "the placeholder is carried through verbatim for the executor to substitute"
        );
    }

    #[test]
    fn refuses_a_poll_url_whose_brace_group_is_not_the_code_placeholder() {
        // A typo would otherwise be polled verbatim for the grant's whole lifetime,
        // and the login would report an expiry instead of naming the bad config.
        for bad in [
            "https://auth.example.invalid/poll/{}",
            "https://auth.example.invalid/poll/{codes}",
            "https://auth.example.invalid/poll/{code",
            "https://auth.example.invalid/{code}/poll}",
        ] {
            let err = Config::parse(&device_yaml(bad), stub_lookup)
                .expect_err("a placeholder the executor cannot substitute is refused at load");
            assert!(
                err.to_string().contains("device_poll_url"),
                "{bad} should name the offending field, got: {err}"
            );
        }
    }

    #[test]
    fn refuses_a_code_placeholder_in_the_device_auth_url() {
        // The initiate request is made before any device code exists, so there is
        // nothing to substitute there.
        let yaml = concat!(
            "keys:\n  grok: $G\n",
            "providers:\n  - id: grok-cli\n    key: grok\n",
            "oauth:\n  - provider: grok-cli\n",
            "    device_auth_url: https://auth.example.invalid/codes/{code}\n",
            "    device_poll_url: https://auth.example.invalid/poll\n",
        );
        let err = Config::parse(yaml, stub_lookup)
            .expect_err("there is no device code yet to place there");
        assert!(err.to_string().contains("device_auth_url"), "{err}");
    }

    #[test]
    fn combo_gate_fields_default_off_and_parse_when_named() {
        // Absent fields are the pre-EXEC-05 contract: no gate, permissive
        // privacy. Named fields carry through verbatim.
        let yaml = concat!(
            "keys:\n  k: v\ncombos:\n",
            "  - id: open\n    strategy: priority\n    targets: [a/m]\n",
            "  - id: gated\n    strategy: priority\n    targets: [a/m]\n",
            "    free_only: true\n    privacy_tier: zdr\n",
        );
        let cfg = Config::parse(yaml, |_| Ok(Some("v".to_owned()))).expect("config parses");
        let (open, gated) = (&cfg.combos[0], &cfg.combos[1]);
        assert!(!open.free_only, "absent free_only is off");
        assert_eq!(open.privacy_tier, None, "absent privacy_tier is the open lane");
        assert!(gated.free_only);
        assert_eq!(
            gated.privacy_tier,
            Some(ar_registry::free::PrivacyTier::Zdr)
        );
    }
}
