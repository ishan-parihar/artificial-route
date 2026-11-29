# CONTEXT PACK — context-pack-2026-11-29-fallback-rotation-architecture

## READING CONTRACT

One message, one file: every input this round needs is below. Do not open repository files to re-read
what is already quoted here — that spends your tool calls and adds nothing.

- Cite by anchor: `# SECTION <NAME>` or `# FILE: <path> (lines a,b)`. A finding that rests on a figure
  must name its anchor and keep the figure's evidence class (`[LIVE]`, `[CERT]`, `[IN-SAMPLE]`,
  `[PRIOR]`, `[UNCONFIRMED]`). A figure with no anchor is an assumption: label it one.
- Lens families, where the pack carries them, are instruments, not vocabulary. Naming a lens earns
  nothing; the move the lens forces is the finding.
- If a number you need is absent, say which one and continue under a stated assumption. The report is
  judged on structure, arithmetic and falsifiers, not on filling gaps with plausible values.


# SECTION MEASURED

# FILE: research/audits/context-pack-2026-11-29-fallback-rotation-architecture/MEASURED-2026-11-29.md (lines 1,111)

# MEASURED — basis of every figure quoted in the reviewer prompt

Host: racknerd (107.173.144.77). This file is the owner slice for every number in the
prompt: a figure not in this file is not a figure.

**Re-derivation status, stated up front.** The 30-minute observation block that produced
the original figures is **no longer recoverable and was not re-verified today**. aroute
on racknerd runs as a bare process (`/home/nerd/.local/bin/aroute --config ... serve`)
whose stdout and stderr are both bound to a **pty socket** (`/proc/<pid>/fd/1` and `fd/2`
both point at `socket:[...]`). There is no systemd unit, `journalctl -u aroute` returns
`-- No entries --`, no log file exists under `/var/log`, and there is no tmux session to
scroll back. The prior reading of that text was taken by the operator earlier; it is
recorded below **as a recorded observation, not as a live re-measurement**. Everything in
§6 was re-measured live today from `/metrics`, and it contradicts the storm reading.

Host: racknerd (107.173.144.77), aroute pid 2749547, elapsed ~10.2 h at the time of the
live sample.

# MEASURED — the throttle storm, with the basis and its limits

## 1. Upstream 429s by target — RECORDED, NOT RE-VERIFIED

Recorded from the production log text, a 30-minute observation block, one host.

| target | 429 lines | share |
|---|---|---|
| `nvidia/stepfun-ai/step-5-preview` | 1,289 | 57.1% |
| `cline/baidu/ernie-5.5-flash-preview:free` | 966 | 42.9% |
| **total** | **2,256** | 100% |

Only two targets carry any throttle at all. The other targets in the stacks recorded
zero in the same block.

## 2. Attempt distribution — RECORDED, NOT RE-VERIFIED

Same block and host. Dispatch lines carrying an `attempt=` field.

| attempt | lines |
|---|---|
| 1 | 1,624 |
| 2 | 1,112 |
| 3 | 0 |
| 4 | 0 |
| 5 | 0 |

The channel's head slots are used constantly and its tail never is under primary
strategy. Two readings differ only in what `attempt=3..5` emptiness *caused*, and the
pack resolves that by reading the candidate walk rather than the attempt counter alone:
zero-slot requests resolve at the head, while zero-target requests get refused without
attempt. Both readings are under review, so the raw observations stay uninterpreted.

## 3. Cooldown distribution on 429 — RECORDED, NOT RE-VERIFIED

Same block and host. 429 lines carrying a `cooldown_ms=` field.

| cooldown_ms | lines | meaning |
|---|---|---|
| 3000 | 2,422 | upstream sent **no** `Retry-After` — flat 3 s, which is `DEFAULT_BASE_BACKOFF` |
| other | 4 | upstream supplied a real `Retry-After` |

2,422 / 2,426 = 99.84% of throttles carry the default. Reviewers should trust the
underlying mechanism over the raw count: `# SECTION LAW` defines
`DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(3)`.

## 4. Credential lockout refusals — RECORDED, NOT RE-VERIFIED

Same block and host. Lines carrying the lockout refusal reason.

| reason | lines |
|---|---|
| `all 11 credentials for kilocode are in auth lockout` | 555 |

These cost **zero** round trips. The provider sits at the head of `small-stack` and
every one of its 11 keys is in `auth lockout`, so the chain refuses before dispatch.

## 5. The upstream is healthy — RECORDED, NOT RE-VERIFIED

Recorded from the same block, one host: a direct parallel 20-request probe of
`nvidia/stepfun-ai/step-5-preview` returned **20 / 20 HTTP 200**.

This is the centre of the anomaly in its storm form: the router recorded 1,289
throttles against a target that answered 429 to 0% of a direct probe from the same
host, at the same time.

## 6. Re-measured live today — THIS CONTRADICTS THE STORM READING

Basis: `curl http://127.0.0.1:20128/metrics`, cumulative counters read at the start of
the sample and three samples taken 20 s apart over 40 s on 2026-11-29. Population: all
traffic served by that process in the interval, which is the axe-smoke-warmer sweep and
the operator's own probes.

| counter | at t0 | t0+20 s | t0+40 s | delta over 40 s | rate |
|---|---|---|---|---|---|
| `ar_http_throttled_total` | 18,126 | 18,128 | 18,129 | **3** | **0.075/s = 0.50/min = 270/h** |
| `ar_http_requests_total` | 35,431 | 35,439 | 35,443 | **12** | 0.30/s = 2.00/min |
| `ar_upstream_attempts_total` | 50,826 | 50,832 | 50,834 | **8** | 0.20/s = 1.33/min |

429 ratio in the live window: 3 throttles per 8 upstream attempts = **37.5%**.
Cache events: `hit 0`, `miss 16,457` — `ar_cache_events_total{cache="hit"} 0` confirms
`cached_prefix_tokens` is not merely zero but never once non-zero for this process.
Lane admission: `direct 16,457`, `admitted 0`, `waiting 0`, `shedding 0` — the lane is
never contended right now.

**The consequence for the review, stated plainly.** The storm reading of §1–5 and the
live reading of §6 cannot both describe steady state, because 2,256 throttles in 30
minutes is 75/min while the live rate is 0.50/min — a factor of 150. The 2,256 figure
was therefore either **a burst of about 150x the current rate that has since ended**, or
a miscount of the log text. The reviewer must treat §1–5 as an unverified recorded
observation, and **must not reason about a present-tense storm from it**. Anything that
would still be a defect *at 0.5 throttles/min with 37.5% of upstream attempts returning
429* is a real defect; anything that only looks defective at 75/min is not.

# SECTION VOCAB

# FILE: research/audits/context-pack-2026-11-29-fallback-rotation-architecture/VOCAB-2026-11-29.md (lines 1,65)

# VOCAB — the concepts the reviewer prompt names, defined against this codebase

The prompt uses terms of art that this pack's code does not name in those words. Each
is defined here as it maps onto the code in the LAW sections, so the reviewer is not
left to guess which one is meant.

**provider / credential / account.** A *provider* is a row in the config stacks (e.g.
`nvidia`, `cline`, `kilocode`). A *credential* is one API key belonging to a provider.
`# SECTION LAW-MULTI` shows the posture flag being seeded from `api_keys.len() > 1`, so
a provider with several keys runs in the `multi` posture and a provider with one key
does not. This is the crux of the prompt's question: the coexistence of several
credentials on one provider, and what happens to the model table when it charges one
credential's rate limit against the model.

**multi (the credential posture).** The boolean returned alongside a cooldown by
`charge_failure`. When `multi` is true the throttle is judged to belong to one
credential among several siblings, so the code charges nothing to any table; when
false, the same throttle is charged to the model. `# SECTION LAW-CHARGE` holds both
arms.

**model / combo / target.** A *model* is one upstream model name (`step-5-preview`). A
*target* is `provider:model` together with the config row that supplies it. A *combo* is
a set of targets a stack will try. The word *combo* in `# SECTION STATE` is the same
thing the prompt calls a target, and reading *combo* here for *target* keeps names
target-scoped.

**the chain / the stacks.** The ordered list of targets a request walks. `large-stack`
and `small-stack` are its two configurations. `max_attempts` caps dispatches; the
candidate walk in `# SECTION LAW-LOOP` decides which targets may be dispatched, and the
two counts are independent — which is why `attempt=2` in `# SECTION MEASURED §2` does
not by itself say two targets were tried.

**throttle / 429 / rate limit.** Used interchangeably here. In the LAW sections a
throttle is what `classify_fault` folds into `Fault::Throttled`, whether or not the
upstream used the word rate limit and whether or not it supplied a `Retry-After`.

**cooldown.** The flat interval a target is held out. `DEFAULT_BASE_BACKOFF` is the
value used when the upstream supplies no hint, and `# SECTION MEASURED §3` records that
99.84% of observed throttles landed on it.

**lockout / auth lockout.** `LockReason::Auth` in `# SECTION LAW-ESCALATION`, a
*credential* refusal (401/403 class). Not a throttle (429 class) and not scoped to the
model at all.

**executionKey.** The reference gateway's scoping key: provider **and** model **and**
account. `# SECTION STATE` states this build routes by provider, has no per-account
half, and that the reference's account dimension is therefore absent. The prompt asks
whether the model-scoped charging here loses something the executionKey would catch.

**token-bucket / concurrency cap / fair queuing / AIMD.** The prompt's four mechanisms
by name, none of which exist in this codebase. Token-bucket: a refilling allowance per
credential, reject when empty. Concurrency cap: a ceiling on simultaneous dispatches, a
request instead of a rate. Fair queuing: round-robining the queue across credentials
rather than letting one drain. AIMD: additively raising allowance while a target
answers and multiplicatively cutting it on a fail. They are named here so the reviewer
can rank them as retrofit candidates against `# SECTION LAW-CHARGE` without inventing a
new vocabulary mid-review.

**agentic-experience.** The prompt's term for what an *agent* client — one that pays
for each round trip and cannot read a dashboard — experiences differently from a human
watching a spinner. The pack contains no client-type distinction; whether this
architecture should distinguish them is exactly what the prompt asks.

**meta-proxy.** What aroute is: a proxy that *chooses* among upstreams on each request
rather than forwarding to a fixed one.

# SECTION LIVE-CONFIG

# FILE: research/audits/context-pack-2026-11-29-fallback-rotation-architecture/LIVE-CONFIG-EXTRACT.md (lines 1,162)

# LIVE CONFIG EXTRACT — racknerd production, 2026-11-29

Source: /home/nerd/.config/ar/config.yaml on racknerd (107.173.144.77), the config the
running aroute pid 2749547 loaded. Extracted verbatim except that every `keys:` entry is an
env reference ($AR_KEY_*) and none is a literal, so the credentials block needs no redaction.
Only the sections this review needs are copied: the routing combos in play and the provider
key counts for the four providers the MEASURED section names.

## 1. Key counts (the credential posture) — counted from the providers block

| provider | credentials declared | posture |
|---|---|---|
| `nvidia` | 7 (`key: nvidia` + `nvidia-2`..`nvidia-7`) | multi-credential |
| `cline` | 6 (`key: cline` + `cline-2`..`cline-6`) | multi-credential |
| `kilocode` | 11 (`key: kilocode` + `kilocode-2`..`kilocode-11`) | multi-credential |
| `experiential-labs` | 1 — `key:` only, no `keys:` list (custom_provider, openai-compatible) | single-credential |
| `pgsgrove` | 1 — `key_ref:` only, no keys list (custom_provider) | single-credential |

Counted from the live config. `kilocode`'s 11 matches the refusal string in MEASURED §4
exactly, and `nvidia`'s 7 matches the live config's own comment "every one of the 7 nvidia
keys", so the counting method agrees with two independent statements in the pack.

## large-stack

```yaml
- id: large-stack
  strategy: priority
  objective: quality
  # The pinned head was nvidia/moonshotai/kimi-k3.1-pro. It stopped producing
  # headers on 2026-11-25 and by 2026-11-26 every one of the 7 nvidia keys
  # returned zero bytes on a 200s direct probe, so aroute burned the full 120s
  # per-attempt budget on it before failing over: 1094 hangs in 24h, each one a
  # ~120s stall for the client. Measured through the router on 2026-11-26:
  # large-stack answered in 3.6s when kimi's slot was skipped, and 123.1s /
  # 122.0s on the two runs that paid the hang.
  # 2026-11-26: or-agentic, or-decisions, and the built-in openrouter entry were
  # REMOVED. They were three configs of one upstream and one key pool, and
  # or-agentic is an OpenRouter pass-through: per operator rule 0d only free
  # slugs work there and kimi-k3.1-pro must come from nvidia, not from or. The
  # nvidia route to kimi hangs (>200s, zero bytes), measured 2026-11-26 on a
  # 200s and a 300s probe with laguna as a control answering in 1.8s. So
  # kimi-k3.1-pro is simply absent from this stack until the nvidia route is
  # fixed, and the lane is ordered quality-first per AA Index.
  # max_ttft_ms was 120000, which is what let the hang hide inside the lane's
  # own budget instead of failing over fast. The head now answers in ~2.3s, so
  # 10s fails over to gpt-6-luna (1.4s) rather than stalling the request.
  # AR-3: five targets, so the global cap of three is raised -- without the
  # raise targets four and five are unreachable, which is the defect this
  # field exists to remove. Six on 2026-11-27, back to five when minimax
  # (262144 context) was removed under the lane's 1M rule.
  max_attempts: 5
  # experiential-labs/gpt-6-luna is NOT at the head of this lane: the
  # experiential-labs key is ONE credential shared by experiential-labs,
  # exp-systemone and exp-decisions, and it draws on a 1M tokens/day free
  # pool. This lane consumed 1,428,993 tokens on 2026-11-26, so aroute
  # reserves the daily budget and answers 429 chain_throttled with a ~20h
  # cooldown even though the upstream itself still answers 200 (verified
  # from both hosts). A budget-limited target must never lead a lane and
  # must never be the only route, or one exhausted day takes the whole lane
  # down. It stays in the chain, demoted behind targets on independent
  # pools.
  targets:
  - experiential-labs/deepseek-v4.1-flash
  - pgsgrove/deepseek-v4.1-flash-1017
  - experiential-labs/gpt-6-luna
  - nvidia/stepfun-ai/step-5-preview
  - cline/baidu/ernie-5.5-flash-preview:free
  steps:
  - target: experiential-labs/deepseek-v4.1-flash
    fallback_only_on_quota_exhaustion: false
    id: deepseek-v4.1-flash
  - target: pgsgrove/deepseek-v4.1-flash-1017
    fallback_only_on_quota_exhaustion: false
    id: deepseek-v4.1-flash-1017
  - target: experiential-labs/gpt-6-luna
    fallback_only_on_quota_exhaustion: false
    id: gpt-6-luna
  - target: nvidia/stepfun-ai/step-5-preview
    fallback_only_on_quota_exhaustion: false
    id: step-5-preview
  - target: cline/baidu/ernie-5.5-flash-preview:free
    fallback_only_on_quota_exhaustion: false
    id: ernie-5.5-flash-preview
  context_length: 1048576
```

## small-stack

```yaml
- id: small-stack
  strategy: priority
  objective: speed
  targets:
  - kilocode/nvidia/nemotron-3.5-super-vl:free
  - nvidia/stepfun-ai/step-5-preview
  - experiential-labs/gpt-6-luna
  steps:
  - target: kilocode/nvidia/nemotron-3.5-super-vl:free
    fallback_only_on_quota_exhaustion: false
    id: nemotron-3.5-super-vl
  - target: nvidia/stepfun-ai/step-5-preview
    fallback_only_on_quota_exhaustion: false
    id: step-5-preview
  - target: experiential-labs/gpt-6-luna
    fallback_only_on_quota_exhaustion: false
    id: gpt-6-luna
  context_length: 1048576
```

## 3. Fragmentation: how many combos route to each target

Computed from the live config. A target that several combos route to shares **one**
`provider:model` key in the throttle table, whether or not those combos are distinct, and
regardless of which slot the target occupies in each.

| target | combos routing to it |
|---|---|
| `experiential-labs/gpt-6-luna` | **4** — `large-stack` (3), `small-stack` (3), `fast-quality` (2), `gpt-6-luna` (1) |
| `nvidia/stepfun-ai/step-5-preview` | **4** — `large-stack` (4), `small-stack` (2), `fast-quality` (3), `step-5-preview` (1) |
| `experiential-labs/deepseek-v4.1-flash` | **3** — `large-stack` (1), `fast-quality` (4), `deepseek-v4.1-flash` (1) |
| `kilocode/nvidia/nemotron-3.5-super-vl:free` | **3** — `small-stack` (1), `beam-free` (1), `nemotron-3.5-super-vl` (1) |
| `pgsgrove/deepseek-v4.1-flash-1017` | **2** — `large-stack` (2), `pgsgrove/deepseek-v4.1-flash-1017` (1) |
| `cline/baidu/ernie-5.5-flash-preview:free` | **2** — `large-stack` (5), `fast-quality` (5) |
| `exp-systemone/jev-latest`, `clef`, `clef-flash` | **2** each — own combo plus `decision-pool` |
| remaining 7 targets | **1** each — single-combo |

`nvidia/stepfun-ai/step-5-preview` is the target that carried 1,289 of the 2,256 recorded
throttles. It is routed to by four distinct combos, on a provider holding 7 credentials, all
under one `provider:model` key. The single-credential providers — `experiential-labs` and
`pgsgrove` — each have exactly one credential, so they take the *other* `charge_failure`
arm from nvidia's siblings even when both are throttled by the same upstream event.

The credential the config comments warn about is the reverse case: `experiential-labs` is
one credential serving three providers (itself, exp-systemone, exp-decisions) on a shared
1M-token/day pool. One `provider:model` key cannot express that sharing.

## 4. Dead-combo register, verbatim from the live config's own comments (2026-11-29)

The live config documents its own dead spots; these are quoted, not inferred:

- `beam-free` — "This combo is therefore single-target on a dead provider: it returns
  402/upstream_unavailable and has nothing to fail over to." Left in place: §0.
- `nemotron-3.5-super-vl` — "BOTH targets are dead" — kilocode 401 INVALID_TOKEN on all
  11 `AR_KEY_KILOCODE*`, cline 402 insufficient_credits with measured balances $0.00,
  $-0.08, $0.01, $0.01, $0.01, $0.01.

These corroborate the MEASURED §4 figure from the other side: the config itself says all
11 kilocode credentials are dead, which is why every request routed to a kilocode head
was refused without a round trip.

## 5. The credential-shared-pool note, verbatim

From `large-stack`: "experiential-labs/gpt-6-luna is NOT at the head of this lane: the
experiential-labs key is ONE credential shared by experiential-labs, exp-systemone and
exp-decisions, and it draws on a 1M tokens/day free pool. This lane consumed 1,428,993
tokens on 2026-11-26, so aroute reserves the daily budget and answers 429 chain_throttled
with a ~20h cooldown even though the upstream itself still answers 200."

That is the operator's own record of a **token-pool** rate limit — a limit whose unit is
neither model nor credential — being enforced by a router that scopes its table by
provider and model. It is pack evidence that the charging granularity and the limit's
granularity can disagree.

# SECTION LAW

# FILE: crates/ar-route/src/resilience.rs (lines 35,62)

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

# SECTION LAW-ESCALATION

# FILE: crates/ar-route/src/resilience.rs (lines 55,906)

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
    /// Completed `Open → probe → Open` cycles; each one lengthens the window.
    open_cycles: u32,
    /// Half-open probes still unspent.
    probes: u8,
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
    /// Providers holding more than one credential, marked once at boot. The
    /// cooldowns this table charges are endpoint- and model-scoped; a
    /// one-credential fault on a marked provider belongs to the executor's
    /// per-key state instead, so the failure-scope charges consult this set
    /// before cooling a provider every healthy sibling shares.
    multi: Mutex<HashSet<Strng>>,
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
            multi: Mutex::new(HashSet::new()),
        }
    }

    /// Marks `provider` as holding more than one credential.
    ///
    /// Called once at boot from the executor registry: a provider row with a
    /// keyless or single-key `api_keys` stays unmarked and keeps the P0
    /// semantics untouched.
    pub fn mark_multi(&self, provider: &str) {
        let id = Strng::from(provider);
        self.multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id);
    }

    /// Whether `provider` dispatches under more than one credential.
    #[must_use]
    pub fn is_multi(&self, provider: &str) -> bool {
        self.multi
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&Strng::from(provider))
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

    /// Remaining cooldown for `key`, or `None` when the key is usable now.
    ///
    /// Expired entries are swept here, so a caller that keeps asking never
    /// grows the table. This is the *key-only* view; the model-scoped gate is
    /// [`Resilience::is_cooling_for`].
    #[must_use]
    pub fn cooling(&self, key: &str) -> Option<Duration> {
        let mut state = self.state.lock().ok()?;
        let now = Instant::now();
        state.retain(|_, c| c.until > now);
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
        scopes.locks.retain(|_, l| l.until > now);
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
        scopes.locks.retain(|_, l| l.until > now);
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
            },
        );
        applied
    }

    /// Remaining lockout for `provider:model`, or `None` when the model is
    /// usable now. A retired model is not "cooling" — it has no window left to
    /// report — so it reads `None` here and `true` on
    /// [`Resilience::is_cooling_for`].
    #[must_use]
    pub fn model_cooling(&self, provider: &str, model: &str) -> Option<Duration> {
        let mut scopes = self.scopes.lock().ok()?;
        let now = Instant::now();
        scopes.locks.retain(|_, l| l.until > now);
        let remaining = scopes.locks.get(&model_key(provider, model))?.until;
        Some(remaining.saturating_duration_since(now)).filter(|d| *d > Duration::ZERO)
    }

    /// Whether `provider:model` is unusable: the key is cooling, the model is
    /// locked, or either is retired.
    ///
    /// This is the lockout-aware sibling of [`Resilience::is_cooling`], and the
    /// gate a routing caller wants once it knows the model it intends to pick:
    /// a key whose other models are fine should not cost this one its turn.
    #[must_use]
    pub fn is_cooling_for(&self, provider: &str, model: &str) -> bool {
        self.is_cooling(provider)
            || self.model_cooling(provider, model).is_some()
            || self.is_retired_model(provider, model)
    }

    /// Retires `provider:model` outright.
    ///
    /// Upstream's `MODEL_PERMANENTLY_UNAVAILABLE_PATTERNS`: a retired model
    /// 404s/410s on *every* future request, so a cooldown — however long — just
    /// buys one wasted upstream call per window, and at volume that reads as
    /// abuse. Retirement is undone only by a restart.
    pub fn retire_model(&self, provider: &str, model: &str) {
        if let Ok(mut scopes) = self.scopes.lock() {
            let key = model_key(provider, model);
            scopes.locks.remove(&key);
            scopes.retired_models.insert(key);
        }
    }

    /// Retires the whole provider: a deactivated, disabled or suspended
    /// account. The credential behind the key is gone, so there is nothing left
    /// for the other models to fall back to.
    pub fn retire_provider(&self, provider: &str) {
        if let Ok(mut scopes) = self.scopes.lock() {
            scopes.retired_providers.insert(Strng::from(provider));
        }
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
    /// Nothing else moves here: `HalfOpen` is entered by this function and left
    /// by a probe's verdict, so a probe budget that runs out simply keeps
    /// reporting unusable rather than reopening on its own.
    fn refresh(&self, b: &mut Breaker, now: Instant) {
        if b.state != BreakerState::Open {
            return;
        }
        if now.saturating_duration_since(b.opened_at) >= self.reset_window(b.class, b.open_cycles) {
            b.state = BreakerState::HalfOpen;
            b.probes = HALF_OPEN_PROBES;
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
}

/// `provider`+`model` as one map key.
///
/// The joiner is U+001F on purpose: model ids carry `/` (`openai/gpt-4o`) and
/// provider ids carry `-`, so the only unambiguous separator is one no registry
/// id contains.
fn model_key(provider: &str, model: &str) -> Strng {
    Strng::from(format!("{provider}\u{1f}{model}"))
}

/// Base cooldown for a quota-exhausted lockout: until the next UTC midnight.
///
/// Upstream's `getMsUntilTomorrow()`. A day boundary is the honest reading of
/// "your allowance is spent" — a three-second backoff step there is what makes
/// the provider get re-selected until the top-up lands. Locating the next day
/// boundary needs only the epoch read, so no calendar dependency comes with it.
#[must_use]

# SECTION LAW-CHARGE

# FILE: crates/ar-route/src/attempt.rs (lines 753,1408)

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
            // An upstream-stated window is exact: it is not a base to
            // escalate, so it takes the non-escalating lock.
            if let Some(after) = retry_after {
                let cooldown = after.max(DEFAULT_BASE_BACKOFF);
                if multi {
                    return (cooldown, true);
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
            if multi {
                (quota_cooldown(), true)
            } else {
                (
                    resilience.lock_model(
                        provider,
                        model,
                        LockReason::QuotaExhausted,
                        quota_cooldown(),
                    ),
                    true,
                )
            }
        }
        // A throttle answers to both scopes at their own widths: the key takes
        // the backoff and honours `Retry-After`. For multi-credential providers,
        // the executor cools the refused key and rotates, so the router cools
        // nothing and a fresh key's very next request still routes.
        Fault::Throttled if multi => (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true),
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
            // A 400 the request itself provoked is the key's cooldown and
            // nothing more: after a dozen oversized prompts, a breaker that
            // counted them would be blaming the endpoint for our request.
            // Upstream carves out the same class (`isModelCapacityOverloadError`
            // in `circuitBreaker.ts`). All dispatched 400s reach here only
            // after classifier rules have decided to advance.
            // A multi-credential provider fails one credential at a time: the
            // executor's per-key cycling owns that scope, and the model lockout
            // below owns this model. Tripping the shared provider breaker would
            // cool every healthy sibling model for one model's 5xx (the live
            // `glm-5.3-flash` outage), so only single-credential providers tick
            // it here.
            if status != 400 && !multi {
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
    attempt_loop_capped_with_pins(canonical, fallback_chain, exec, resilience, None, max_attempts)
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
    if fallback_chain.is_empty() {
        return Ok(AttemptOutcome::Abort(AbortReport {
            status: StatusCode::SERVICE_UNAVAILABLE,
            reason: "empty fallback chain".to_owned(),
            tried: 0,
            last_provider: None,
            diagnostic: None,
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
        if resilience.is_cooling_for(provider.as_str(), model) {
            tracing::debug!(provider = %provider, model, "skipping cooling target");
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
        // target while it is down. `breaker_state` is the read-only twin of
        // `is_usable`: the probe was already spent above on the cooling gate
        // order, and this branch must not spend another on a provider it is
        // about to skip anyway.
        if !resilience.is_usable(provider.as_str()) {
            tracing::debug!(
                provider = %provider,
                state = ?resilience.breaker_state(provider.as_str()),
                "skipping provider behind an open breaker"
            );
            // An open breaker's window is `opened_at + reset_window` — not
            // exposed per provider, but `is_retired` reports `Open` forever and
            // a retirement has no window worth advertising. A live breaker's
            // remaining time is approximated by the breaker reset ceiling only
            // when it is genuinely open; the cooldown table above is the precise
            // source for key/model windows, so this arm records nothing and the
            // aggregate stays honest to what the tables know.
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
        crate::strategy::TargetLoads::global().acquire(&load_key);
        let verdict = match exec.call(provider, &attempt).await {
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
                // The first-byte gate: a streamed attempt is only committed
                // once its first byte crosses (or the window gives up on it).
                // The client's 200 + SSE headers are sent when this loop
                // returns, so until then a 200 whose stream dies byte-less is
                // still failover-able — and that is exactly the shape nvidia's
                // transport drops produce (a 2xx, then a decode error on the
                // first body read, swallowed to an early end at the exec
                // boundary). Without the gate the client gets a zero-frame
                // truncated stream and never learns another member existed.
                //
                // There is deliberately **no answer gate here**. A first byte
                // only proves bytes; what they *were* cannot be judged from this
                // loop, because by the time an answer-shaped verdict existed the
                // headers would already be committed and a 502 could only
                // truncate the body the client is mid-way through reading. That
                // verdict belongs where the body is actually assembled — the
                // relay in `ar-server` — which is what re-asks the chain when a
                // stream closes having delivered nothing (AR-8).
                if canonical.stream
                    && matches!(step, Step::Success)
                    && let StreamGate::Empty =
                        gate_first_byte(&mut upstream, FIRST_BYTE_WINDOW).await
                {
                    tracing::warn!(
                        provider = %provider,
                        model,
                        "2xx stream produced no bytes; failing over"
                    );
                    step = Step::Failover { status: 502 };
                    rule = "empty_stream";
                }
                match step {
                    Step::Success => {
                        // Success clears all error state for this key
                        // (`connectionCooldown.ts`), so the next failure of an
                        // otherwise-healthy provider starts from `base` again — and
                        // closes the breaker, since a working call is proof the
                        // provider is back.
                        resilience.record_success(provider.as_str());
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
                        return Ok(AttemptOutcome::Abort(AbortReport {
                            status,
                            reason: abort_reason(status),
                            tried,
                            last_provider: Some(provider.clone()),
                            diagnostic: Some(diagnostic),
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
                        last_diagnostic = Some(diagnostic);
                        let mut quota = quota_seen;
                        let (cooldown, throttled) = charge_failure(
                            resilience,
                            provider,
                            model,
                            status,
                            &body_text(&upstream),
                            upstream.retry_after,
                            &mut quota,
                        );
                        quota_seen |= quota;
                        clear_stale_pin(pins, canonical.session.as_deref(), provider);
                        // This target is done: the request moves to the next one.
                        crate::strategy::TargetLoads::global().release(&load_key);
                        tracing::warn!(
                            provider = %provider,
                            upstream_model = model,
                            attempt = tried,
                            status,
                            classifier_rule = rule,
                            cooldown_ms = cooldown.as_millis() as u64,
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
                return Ok(AttemptOutcome::Abort(AbortReport {
                    status: StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
                    reason: "client disconnected".to_owned(),
                    tried,
                    last_provider: Some(provider.clone()),
                    diagnostic: None,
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
                }
            }
        };
        if verdict.retry {
            earliest_throttled = Some(
                earliest_throttled.map_or(verdict.cooldown, |prev: Duration| prev.min(verdict.cooldown)),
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
    ))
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

# SECTION LAW-CLASSIFY

# FILE: crates/ar-route/src/attempt.rs (lines 712,727)

fn classify_fault(status: u16, body: &str) -> Fault {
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


# SECTION LAW-LOOP

# FILE: crates/ar-route/src/attempt.rs (lines 960,1408)

pub async fn attempt_loop_capped_with_pins<E: Executor + ?Sized>(
    canonical: &CanonicalRequest,
    fallback_chain: &[ChainTarget],
    exec: &E,
    resilience: &Resilience,
    pins: Option<&crate::lkgp::LkgpPins>,
    max_attempts: usize,
) -> Result<AttemptOutcome, RouteError> {
    if fallback_chain.is_empty() {
        return Ok(AttemptOutcome::Abort(AbortReport {
            status: StatusCode::SERVICE_UNAVAILABLE,
            reason: "empty fallback chain".to_owned(),
            tried: 0,
            last_provider: None,
            diagnostic: None,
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
        if resilience.is_cooling_for(provider.as_str(), model) {
            tracing::debug!(provider = %provider, model, "skipping cooling target");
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
        // target while it is down. `breaker_state` is the read-only twin of
        // `is_usable`: the probe was already spent above on the cooling gate
        // order, and this branch must not spend another on a provider it is
        // about to skip anyway.
        if !resilience.is_usable(provider.as_str()) {
            tracing::debug!(
                provider = %provider,
                state = ?resilience.breaker_state(provider.as_str()),
                "skipping provider behind an open breaker"
            );
            // An open breaker's window is `opened_at + reset_window` — not
            // exposed per provider, but `is_retired` reports `Open` forever and
            // a retirement has no window worth advertising. A live breaker's
            // remaining time is approximated by the breaker reset ceiling only
            // when it is genuinely open; the cooldown table above is the precise
            // source for key/model windows, so this arm records nothing and the
            // aggregate stays honest to what the tables know.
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
        crate::strategy::TargetLoads::global().acquire(&load_key);
        let verdict = match exec.call(provider, &attempt).await {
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
                // The first-byte gate: a streamed attempt is only committed
                // once its first byte crosses (or the window gives up on it).
                // The client's 200 + SSE headers are sent when this loop
                // returns, so until then a 200 whose stream dies byte-less is
                // still failover-able — and that is exactly the shape nvidia's
                // transport drops produce (a 2xx, then a decode error on the
                // first body read, swallowed to an early end at the exec
                // boundary). Without the gate the client gets a zero-frame
                // truncated stream and never learns another member existed.
                //
                // There is deliberately **no answer gate here**. A first byte
                // only proves bytes; what they *were* cannot be judged from this
                // loop, because by the time an answer-shaped verdict existed the
                // headers would already be committed and a 502 could only
                // truncate the body the client is mid-way through reading. That
                // verdict belongs where the body is actually assembled — the
                // relay in `ar-server` — which is what re-asks the chain when a
                // stream closes having delivered nothing (AR-8).
                if canonical.stream
                    && matches!(step, Step::Success)
                    && let StreamGate::Empty =
                        gate_first_byte(&mut upstream, FIRST_BYTE_WINDOW).await
                {
                    tracing::warn!(
                        provider = %provider,
                        model,
                        "2xx stream produced no bytes; failing over"
                    );
                    step = Step::Failover { status: 502 };
                    rule = "empty_stream";
                }
                match step {
                    Step::Success => {
                        // Success clears all error state for this key
                        // (`connectionCooldown.ts`), so the next failure of an
                        // otherwise-healthy provider starts from `base` again — and
                        // closes the breaker, since a working call is proof the
                        // provider is back.
                        resilience.record_success(provider.as_str());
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
                        return Ok(AttemptOutcome::Abort(AbortReport {
                            status,
                            reason: abort_reason(status),
                            tried,
                            last_provider: Some(provider.clone()),
                            diagnostic: Some(diagnostic),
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
                        last_diagnostic = Some(diagnostic);
                        let mut quota = quota_seen;
                        let (cooldown, throttled) = charge_failure(
                            resilience,
                            provider,
                            model,
                            status,
                            &body_text(&upstream),
                            upstream.retry_after,
                            &mut quota,
                        );
                        quota_seen |= quota;
                        clear_stale_pin(pins, canonical.session.as_deref(), provider);
                        // This target is done: the request moves to the next one.
                        crate::strategy::TargetLoads::global().release(&load_key);
                        tracing::warn!(
                            provider = %provider,
                            upstream_model = model,
                            attempt = tried,
                            status,
                            classifier_rule = rule,
                            cooldown_ms = cooldown.as_millis() as u64,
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
                return Ok(AttemptOutcome::Abort(AbortReport {
                    status: StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
                    reason: "client disconnected".to_owned(),
                    tried,
                    last_provider: Some(provider.clone()),
                    diagnostic: None,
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
                }
            }
        };
        if verdict.retry {
            earliest_throttled = Some(
                earliest_throttled.map_or(verdict.cooldown, |prev: Duration| prev.min(verdict.cooldown)),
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
    ))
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

# SECTION LAW-MULTI

# FILE: crates/ar-server/src/app.rs (lines 446,457)

        let resilience = Arc::new(Resilience::new());
        // Multi-credential providers fail one key at a time; marking them here
        // routes those failures to the executor's per-key cooldowns instead of
        // this table's provider-scope charges (`attempt::charge_failure`). An
        // OAuth row rotates sessions inside ar-exec and stays
        // single-credential at this table's scope.
        for provider in &config.providers {
            if provider.api_keys.len() > 1 {
                resilience.mark_multi(provider.id.as_str());
            }
        }


# SECTION STATE

# FILE: docs/29-routing-quality.md (lines 121,151)

## 3. What was deliberately not changed

| not changed | why |
|---|---|
| `fill-first` ≡ `priority` | the reference's `fill-first` is **also** a pass-through at the combo level (`applyStrategyOrdering.ts`: "preserving priority order"). Its real effect is at the *account* level, which this build does not have. The duplication is faithful. |
| the random strategies draw from a deterministic cursor | a deliberate decision (`strategy.rs` module docs): a routing decision an operator cannot re-derive from its inputs is one nobody can debug. `random` now *shuffles* — it is a different distribution from `round-robin` — but it is still seeded deterministically. |
| `fusion`'s pick result is computed and discarded by the server | by design: the fan-out is the dispatch, and `pick` answers for the panel leader only. |
| no attempt-loop backoff | the reference retries the same target up to `maxRetries`; this port has none, and a failed stage ends the chain. A same-target retry in a *fallback* chain would re-spend the prompt against an endpoint that already refused it. The reference's own `failoverBeforeRetry` is opt-in for the same reason. |
| `MAX_ATTEMPTS = 3` | one winner plus two fallbacks. The reference allows 30 global attempts; three is the documented P0 number and the request deadline is the real budget. |

## 4. The remaining gap, stated honestly

**`cached_prefix_tokens` is still always 0.** `cache-optimized` therefore still
degrades to `context-relay` (an HRW affinity) and then to `priority`. The
signal needs a prefix-token count per provider per conversation, which means
the cache layer has to report what it cached — the `ar-cache` affinity digest
computes a prefix hash but does not publish its length. That is a change to
`ar-cache`, not to the router, and it is **not** done.

**The quota signal is coarse.** One window per provider, not per model or per
account. The reference keys on `executionKey` — provider, model *and* account —
so a combo repeating one model across accounts spreads per account. This build
routes by provider, and the account half of that key does not exist here.

**`in_flight` is now live.** The attempt loop acquires the target on dispatch
and releases it on every exit — success, abort, failover, transport failure and
client disconnect. The count is the one signal an *observation* cannot supply:
an observation is a past measurement, in-flight is a present count. `p2c`'s load
term was always zero before this, so the strategy could not prefer an idle
target over a busy one.


# SECTION STATE-GAPS

# FILE: docs/21-remaining-gaps.md (lines 12,143)

## T1 — the 12-hour soak claim (P6's last open row)

Owner: `docs/05-roadmap.md` P6 accept line, `docs/02` soak row.

- Harness exists (`scripts/soak.sh`), 3-minute proof recorded, RSS flat ~26MB.
- Three 12h attempts failed for non-ar reasons: operator `pkill -f` at 54 min
  (the pattern matched the soak's own server — hence the kill-by-PID rule),
  host SIGBUS at 1h52m, and the current in-flight run's CSV is not on disk
  (no `/tmp/ar-soak*.csv`, no harness process found 2026-10-17).
- **Gap:** one unattended 12h run against a *released* musl binary, kill by
  PID, CSV preserved. Nothing else in P6 blocks.
- Cost: wall-clock only. Do not relaunch inside a session that will end
  first; launch detached (`systemd-run --user` or `nohup` with CSV outside
  `/tmp` so a reboot cannot eat it).

## T2 — stream-envelope unwrap + mid-stream error peek (MW2's P2 tail)

**Status 2026-10-18: open.** A probe of the API-key cline row found plain OpenAI SSE (44 frames, usage, `[DONE]`) and no `{success,data}` envelope. The unwrap waits for an OAuth cline session that streams the envelope. See docs/22 (T2, D7).

Owner: `docs/07-blockers.md` MW2 row ("Stream unwrap is P2 pending a gateway
probe").

- State: non-stream cline envelopes are stripped (MW2, shipped); the
  *streamed* cline reply still wraps frames in `{"success":…,"data":…}`, and a
  mid-stream error frame is relayed as data rather than failed over.
- **Gap:** the gateway probe (what does the cline SSE skin actually look like
  per frame?) then the `UsageTee`-side unwrap for that executor family,
  mirroring the non-stream arm.
- Cost: one probe + one unwrap site; risk is misclassifying a legitimate
  `data` payload as the envelope — needs the probe first, not guesswork.

## T3 — empty/degenerate 200 detection in the attempt loop (B2)

**Status 2026-10-18: closed for the non-streamed arm** (docs/22, D5, one classified-empty failover per request). The streamed arm stays open: the first-byte gate sees bytes, not content, and a stream cannot fail over after it commits.

Owner: `docs/07-blockers.md` B2 (kimi-k3 5/10 empty; "highest-value item
here").

- State: MW1 covers 200-with-`error`-object for non-stream; MW5 covers
  first-byte gates for stream. Neither covers *200 with content-shaped
  failure*: empty `content`, degenerate filler (`'<|close|>!'`), or
  reasoning-only output burning the whole token budget (glm-5.3 with
  `max_tokens<1500` — recorded in AROUTE_BUGS as a known non-bug upstream,
  but aroute still counts it a success and `least-used` keeps selecting the
  sick target).
- **Gap:** a content-shape classifier on the buffered non-stream body
  (empty/degenerate → failover with the same charge path as MW1), and the
  same verdict for the streamed arm before first commit (we already hold the
  first chunk there — MW5's re-wrap point is the natural site).
- Risk: false positives failing over good answers (code-heavy replies,
  whitespace-only content for some modalities). Needs a measured corpus
  before the threshold is set, not a heuristic.

## T4 — catalog hygiene: B3's retirement wall

Owner: `docs/07-blockers.md` B3.

- State: 12 of small-stack's 15 targets resolve through
  `stealth/space-bunny-alpha`, labelled "retires Oct 5" — i.e. already past
  date. Every probe this week still returned 200s, so the label is either
  stale or the retirement is rolling.
- **Gap:** the discovery tick watching for the successor id was the recorded
  step and has not been watched to conclusion; the config still carries the
  dependency. Decide: prune the 12 targets proactively, or wait for the
  catalog to say what replaced it.
- Cost: one config edit once the successor id is known; until then it is a
  monitoring task, not an implementation one.

**Status 2026-10-18: no successor id exists in any reachable catalog.** Live
cline model list (auth'd, 2026-10-18) carries no `bunny`/`space` id at all;
the compiled registry has none either. kilocode.org is unreachable from this
box (SSL handshake timeouts on every endpoint, curl included) so its live
catalog could not be read — its serving path still works through aroute
(small-stack 200s via laguna), which suggests the reachability failure is
client-side or regional, not an outage. Current small-stack (both boxes) no
longer references space-bunny targets — the config was pruned to two target
ids at some point after B3 was written, so the retirement wall no longer
bites. Re-open only if a future config edit reintroduces a `stealth/*` id.

## T5 — Gemini response translation (B4)

**Status 2026-10-18: closed for the non-streamed arm** (docs/22, D6), verified against a live `gemini-2.5-flash` reply. The streamed relay is unchanged by contract.

Owner: `docs/07-blockers.md` B4.

- State: gemini authenticates and answers, but in its own
  `{"candidates":[…]}` envelope; OpenAI-dialect clients see no choices. The
  streaming pass-through is a documented contract and stays.
- **Gap:** `ar-translate` gains a `gemini_to_canonical` for the non-stream
  arm, same shape as the Anthropic/Responses inbound translators.
- Cost: one translator + dispatch arm + golden tests; the envelope is small
  and stable.

## T6 — B1's guardrail-model answer rate

Owner: `docs/07-blockers.md` B1.

**Status 2026-10-18: closed, no change needed.** `nemotron-3.5-content-safety:free`
no longer appears in any combo on either box — local `~/.config/ar/config.yaml`
and the VPS config both carry a small-stack of exactly two target ids (laguna,
nemotron-super-vl) with no `content-safety` string anywhere in the file. The
17% figure predates that prune. The registry-vs-config question is moot for
one occurrence; if a second guardrail model appears, re-open with the
`moderation:` card-flag proposal.

## T7 — modelRoles routing after the free-stack trim (operator config, not code)

Owner: none in-repo; `~/.omp/agent/config.yml` is harness-side.

**Status 2026-10-18: closed.** Roles resolve against `models.yml` providers,
not against aroute directly — `aroute/free-stack` is provider `aroute` + model
`free-stack`, which routes. The user's own edits had already fixed
`advisor/task/smol`; the two remaining broken roles were repointed and
verified live (`web: aroute/small-stack`, `default: aroute/free-stack`;
checkpoint `pre-t7-modelroles`). small-stack answers 200 with content;
free-stack's transient 503s were nvidia-key cooldown state (direct upstream
probe returned 200), not routing — self-healing per the resilience design.

## T8 — discovery scheduler cadence (partial reversal, recorded)

Owner: `docs/02` deferred table, discovery row; `crates/ar-registry/src/discovery.rs:5`.

**Status 2026-10-18: closed with rationale.** The 24-hour sweep is a
hosted-service concern: there, one operator's catalog edit must reach every
tenants' cache on a schedule. Here the proxy and the config are the same
operator's machine — `DiscoveredCatalog`'s TTL tick keeps the union fresh
during a long-lived serve, and `aroute models --refresh` covers the explicit
path. A second, scheduled sweep would add a timer that can only race the
tick for the same effect. The `docs/02` row should read "closed by
decision" rather than "partially reversed"; the cadence difference is
intentional, not pending work.


# SECTION ANALYSIS

# FILE: crates/ar-route/src/strategy.rs (lines 346,937)

pub enum Strategy {
    // ---- lean-routing (P0) ----
    /// First-ranked candidate; drain it before the next.
    Priority,
    /// Cycle candidates in order. A single [`AtomicU64`] counter, no lock.
    RoundRobin,
    /// Cheapest known input price wins; unpriced candidates sort last.
    CostOptimized,
    /// Stick to the last provider that succeeded for this session, else
    /// fall back to [`Strategy::Priority`] ordering.
    Lkgp,

    // ---- load-shaped (targetSorters.ts) ----
    /// Roulette-wheel draw over `Candidate::weight`.
    Weighted,
    /// Keep the incoming order and let the attempt loop drain the head. An
    /// identity comparator in the reference too, and for the same reason.
    FillFirst,
    /// Power of two choices: draw two distinct, take the healthier one. Beats
    /// uniform random on tail latency for the same cost, which is why both
    /// exist. "Healthier" is [`TargetLoad::p2c_score`]: success rate and inverse
    /// latency add, live load subtracts, and an unobserved target sits at the
    /// reference's neutral so the draw degrades to a load comparison.
    P2c,
    /// Fewest requests served wins, then fewest in flight, then `rank`. The
    /// first key is cumulative and keyed per target, so a combo listing one
    /// model across several providers spreads across providers instead of
    /// draining whichever it started on (#7015).
    LeastUsed,
    /// Uniform draw.
    ///
    /// A **Fisher-Yates shuffle** over the candidates, so the winner is a
    /// genuine draw rather than a counter's next value. It used to share
    /// `round-robin`'s comparator verbatim, which made the two names one
    /// behaviour: `fetch_add % len` walks the list in order, so "random" was
    /// a deterministic cycle wearing a random name. The reference's `random`
    /// is a shuffle (`applyStrategyOrdering.ts`, `fisherYatesShuffle`), and
    /// the two are now different strategies again.
    ///
    /// The shuffle is seeded from the shared cursor rather than from a
    /// cryptographic RNG, for the same reason every other draw here is: a
    /// decision an operator cannot re-derive from its inputs is a decision
    /// nobody can debug. The distribution is still uniform over the pool.
    Random,
    /// Uniform draw over *distinct providers*, so two models on one provider
    /// cannot come up back to back.
    StrictRandom,

    // ---- quota-shaped (quotaStrategies / headroomRanking / quotaShare) ----
    /// Most free fraction of its window wins. Unmonitored pools rank first.
    Headroom,
    /// Soonest window rollover wins: that is the soonest free capacity.
    ResetWindow,
    /// Most free fraction, discounted as a pool nears exhaustion.
    ResetAware,
    /// Reset-aware score, load-weighted by live in-flight. An unknown quota
    /// ranks last but is never removed from the list.
    QuotaWeighted,
    /// DRR order by normalised weight, then power-of-two over live in-flight.
    QuotaShareFair,
    /// Spends the quota closest to being lost: highest usable fraction per hour
    /// until its window rolls, so a full window closing soon outranks an equally
    /// full one that holds for days.
    ///
    /// **Placement divergence** from the reference, which ranks a provider's
    /// multiple OAuth *connections* inside credential selection; this build is
    /// one credential per provider, so the strategy ranks combo targets
    /// instead. See `docs/audit-notes.md`.
    ExpiryFirst,

    // ---- context-shaped (promptCacheAffinity / sortTargetsByContextSize) ----
    /// Pure prefix pin: the HRW leader for this conversation.
    ContextRelay,
    /// Largest context window wins. A long prompt goes to a big model instead
    /// of discovering the limit as a 400.
    ContextOptimized,
    /// Most already-cached prefix tokens, affinity breaking ties.
    CacheOptimized,

    // ---- panel-shaped (dispatchPrelude) ----
    /// Panel leader: affinity, among the targets the pre-dispatch expansion
    /// kept.
    Fusion,
    /// First stage of a chain: config order, among the same kept targets.
    Pipeline,

    /// The `auto/*` family: the sixteen-factor virtual factory, resolved per
    /// request.
    ///
    /// The name carries the spelling because the family has variants
    /// (`auto/cheap`, `auto/coding`, …) and the request path needs to know
    /// *which* one. `as_str` hands the spelling back; the server resolves it
    /// through [`crate::virtual_combo`], the same factory the `auto/*` *model*
    /// name uses.
    Auto(&'static str),

    /// A strategy this build does not carry: a typo, or a name upstream
    /// spells and this build does not.
    Deferred(&'static str),
}

impl Strategy {
    /// Parses the wire/config spelling.
    ///
    /// Every landed name resolves to a real variant, and every name upstream
    /// spells *and* this build does not carry resolves to
    /// [`Strategy::Deferred`] carrying **that** name, so the 501 names the
    /// strategy the operator actually wrote. `auto/*` and typos stay
    /// [`Strategy::Deferred`] rather than crashing at startup — and a typo is
    /// reported as a typo, not filed against the P2 gate as a missing feature.
    ///
    /// `"quota-share"` is the reference's internal spelling of the
    /// fair-share strategy (`INTERNAL_ROUTING_STRATEGY_VALUES`, used by the
    /// auto-minted `qtSd/` combos); `"quota-share-fair"` is the visible one. Same
    /// strategy, both spellings — the variant keeps the visible name so
    /// `as_str` and the decision header never leak an internal value.
    ///
    /// The four aliases are the reference's `normalizeRoutingStrategy`
    /// (`routingStrategies.ts:68-73`): `usage`, `context`, `weekly-reset` and
    /// `reset-window-order` are spellings upstream *accepts on input* and this
    /// build resolves them to the same variants. Without them a combo ported
    /// from an OmniRoute config that used one would resolve to
    /// [`Strategy::Deferred`] and 501 on a strategy this build ships.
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
            "least-used" | "usage" => Self::LeastUsed,
            "random" => Self::Random,
            "strict-random" => Self::StrictRandom,
            "headroom" => Self::Headroom,
            "reset-window" | "weekly-reset" | "reset-window-order" => Self::ResetWindow,
            "reset-aware" => Self::ResetAware,
            "quota-weighted" => Self::QuotaWeighted,
            "quota-share" | "quota-share-fair" => Self::QuotaShareFair,
            "context-relay" => Self::ContextRelay,
            "context-optimized" | "context" => Self::ContextOptimized,
            "cache-optimized" => Self::CacheOptimized,
            "fusion" => Self::Fusion,
            "pipeline" => Self::Pipeline,
            "expiry-first" => Self::ExpiryFirst,
            // The reference's adaptive strategy. The bare `auto` resolves
            // through the virtual factory, exactly like the `auto/*` model
            // names do — a config naming it must not silently collapse to
            // config order.
            "auto" => Self::Auto("auto"),
            other if other.starts_with("auto/") => {
                // Only a name this build carries becomes an `Auto` strategy:
                // `auto/quality` is not one of the eight variants, and
                // resolving it to the factory would silently serve `auto`'s
                // weights under a name that promised something else. It stays
                // `Deferred` so the 501 names what the operator wrote.
                if crate::auto::AutoVariant::parse(other).is_some() {
                    Self::Auto(match other {
                        "auto/coding" => "auto/coding",
                        "auto/fast" => "auto/fast",
                        "auto/cheap" => "auto/cheap",
                        "auto/smart" => "auto/smart",
                        "auto/chaos" => "auto/chaos",
                        "auto/offline" => "auto/offline",
                        "auto/lkgp" => "auto/lkgp",
                        _ => "auto",
                    })
                } else {
                    Self::Deferred("auto")
                }
            }
            _ => Self::Deferred("unknown"),
        }
    }

    /// Canonical config spelling, used in the `x-ar-decision` header.
    #[must_use]
    pub fn as_str(self) -> &'static str {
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
            Self::Auto(name) => name,
            Self::Deferred(_) => "deferred",
        }
    }

    /// Every strategy this build names, for `ar combo` / `/models` discovery.
    ///
    /// Includes the deferred entry, because a surface that lists what it cannot
    /// do is more useful than one that silently omits it.
    #[must_use]
    pub fn all() -> &'static [Strategy] {
        use Strategy::{
            CacheOptimized, ContextOptimized, ContextRelay, CostOptimized, Deferred, ExpiryFirst,
            FillFirst, Fusion, Headroom, LeastUsed, Lkgp, P2c, Pipeline, Priority, QuotaShareFair,
            QuotaWeighted, Random, ResetAware, ResetWindow, RoundRobin, StrictRandom, Weighted,
        };
        &[
            Priority,
            RoundRobin,
            CostOptimized,
            Lkgp,
            Weighted,
            FillFirst,
            P2c,
            LeastUsed,
            Random,
            StrictRandom,
            Headroom,
            ResetWindow,
            ResetAware,
            QuotaWeighted,
            QuotaShareFair,
            ExpiryFirst,
            ContextRelay,
            ContextOptimized,
            CacheOptimized,
            Fusion,
            Pipeline,
            Deferred("auto"),
        ]
    }

    /// The concrete name a [`Strategy::Deferred`] stands for, when it is a
    /// known-unimplemented name. `None` for live strategies and for typos.
    #[must_use]
    pub fn deferred_name(self) -> Option<&'static str> {
        match self {
            Self::Deferred(name) => Some(name),
            _ => None,
        }
    }
}

impl std::fmt::Display for Strategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deferred("unknown") => f.write_str("unknown"),
            Self::Deferred(name) => f.write_str(name),
            live => f.write_str(live.as_str()),
        }
    }
}

/// Chooses the provider for one request.
///
/// `session` is read by [`Strategy::Lkgp`] and by the two affinity-ranked
/// strategies, which use it as the prefix-pin key; pass `None` otherwise. It is
/// borrowed, never cloned — a hot path that allocates per request is how the
/// RAM budget in `docs/00-overview.md` goes out the window.
///
/// The pin is **not** model-scoped on this path: [`pick`] receives no model, so
/// every model reached through one session key shares a pin. Callers that hold
/// `canonical.model` should call [`pick_for_model`] instead; this stays the
/// model-free entry point so existing call sites keep compiling.
///
/// # Errors
/// - [`RouteError::NoCandidates`] when `candidates` is empty.
/// - [`RouteError::DeferredStrategy`] for [`Strategy::Deferred`].
///
/// [`docs/02`]: the retry/fail-over classification is in
/// [`crate::attempt::classify_status`], not here.
pub fn pick(
    strategy: Strategy,
    session: Option<&str>,
    candidates: &[Candidate],
    rr: &AtomicU64,
    lkgp: Option<&crate::lkgp::LkgpPins>,
) -> Result<ProviderId, RouteError> {
    route(strategy, session, MODEL_SCOPE, candidates, rr, lkgp, None)
}

/// [`pick`] with the requested `model` in scope, so the prefix pin is per-model.
///
/// Two models reached through one session key no longer share a pin: the model
/// is a component of the `ar-cache` affinity digest, so the same conversation
/// asked for `gpt-4o` and for `mixtral` resolves to two independent HRW
/// leaders. That is what a caller wants as soon as the conversation's model can
/// change — otherwise the second model's requests all land on whichever
/// provider the *first* model's pin named.
///
/// Every other parameter, and every strategy, behaves exactly as in [`pick`].
///
/// # Errors
/// As [`pick`].
pub fn pick_for_model(
    strategy: Strategy,
    session: Option<&str>,
    model: &str,
    candidates: &[Candidate],
    rr: &AtomicU64,
    lkgp: Option<&crate::lkgp::LkgpPins>,
) -> Result<ProviderId, RouteError> {
    route(strategy, session, model, candidates, rr, lkgp, None)
}

/// [`pick_for_model`] with a cooling gate in front of the ranking.
///
/// `skip` answers "is this candidate not usable right now?" — the caller's
/// `Resilience::is_cooling` is the intended argument. A skipped candidate is
/// removed before ranking, so a cooling provider cannot win `priority` and then
/// cost the attempt loop a round trip to discover it was already known dead.
///
/// When `skip` removes nothing (the common case) the caller's slice is borrowed
/// unchanged and the pick allocates nothing, exactly as [`pick`] does.
///
/// # Errors
/// - [`RouteError::NoCandidates`] when `candidates` is empty, or when `skip`
///   rejects every one of them.
pub fn pick_filtered(
    strategy: Strategy,
    session: Option<&str>,
    model: &str,
    candidates: &[Candidate],
    rr: &AtomicU64,
    lkgp: Option<&crate::lkgp::LkgpPins>,
    skip: &dyn Fn(&Candidate) -> bool,
) -> Result<ProviderId, RouteError> {
    route(strategy, session, model, candidates, rr, lkgp, Some(skip))
}

/// The one body behind all three `pick` entry points.
///
/// `skip` is `None` on the ungated paths so the common case never evaluates a
/// predicate and never copies a candidate.
fn route(
    strategy: Strategy,
    session: Option<&str>,
    model: &str,
    candidates: &[Candidate],
    rr: &AtomicU64,
    lkgp: Option<&crate::lkgp::LkgpPins>,
    skip: Option<&dyn Fn(&Candidate) -> bool>,
) -> Result<ProviderId, RouteError> {
    let pool = Pool::admitted(candidates, skip);
    let candidates = pool.as_slice();
    let Some(first) = candidates.first() else {
        return Err(RouteError::NoCandidates);
    };

    let winner = match strategy {
        Strategy::Priority | Strategy::FillFirst => by_rank(candidates, first),
        Strategy::RoundRobin => by_cursor(candidates, rr),
        Strategy::Random => by_shuffle(candidates, rr),
        Strategy::CostOptimized => by_price(candidates, first),
        Strategy::Lkgp => by_lkgp(session, candidates, lkgp, first),

        Strategy::Weighted => by_weight(candidates, rr),
        Strategy::P2c => by_p2c(candidates, rr),
        Strategy::LeastUsed => by_least_used(candidates, first),
        Strategy::StrictRandom => by_distinct_provider(candidates, rr),

        Strategy::Headroom => by_headroom(candidates, first),
        Strategy::ResetWindow => by_reset_window(candidates, first),
        Strategy::ResetAware => by_reset_aware(candidates, first),
        Strategy::QuotaWeighted => by_quota_weighted(candidates, first),
        Strategy::QuotaShareFair => by_fair_share(model, candidates, first),
        Strategy::ExpiryFirst => by_expiry_first(candidates, first),

        Strategy::ContextRelay => by_affinity(candidates, session, model, first),
        Strategy::ContextOptimized => by_context_window(candidates, first),
        Strategy::CacheOptimized => by_cached_prefix(candidates, session, model, first),
        Strategy::Fusion => fusion_leader(candidates, session, model, first),
        Strategy::Pipeline => pipeline_head(candidates, first),

        // The `auto/*` family is not a comparator: it is a sixteen-factor
        // score over a pool this function does not have (the pool carries
        // latency, circuit state, quota windows and task fitness that a
        // `Candidate` does not carry). The caller resolves it through
        // [`crate::simulate_route`] — the same factory the `auto/*` *model*
        // name uses — and hands the router a finished chain. Reaching here
        // means the caller did not, so the answer is the family's own
        // balanced fallback: the highest-ranked candidate, which is what the
        // factory produces for a single-candidate pool.
        Strategy::Auto(_) => by_rank(candidates, first),

        Strategy::Deferred(_) => return Err(RouteError::DeferredStrategy(strategy)),
    };

    // The served counter is `least-used`'s own accounting, so only `least-used`
    // writes it. Counting every strategy's picks here instead would make one
    // strategy's ranking depend on how much traffic an unrelated one had drawn,
    // and would let a combo flip between two schedulers and lose its history.
    if strategy == Strategy::LeastUsed {
        TargetLoads::global().serve(winner);
    }

    Ok(winner.provider.clone())
}

/// The candidate list after the cooling gate.
///
/// `All` borrows the caller's slice, which is what every ungated pick and every
/// request with nothing cooling gets: zero allocation on the hot path.
///
/// `Kept` owns a filtered copy. `ponytail:` it clones the survivors (a `Strng`
/// refcount bump each) rather than re-typing all twenty sorters over
/// `&[&Candidate]`; the gate is off by default, and one `Vec` per cooled request
/// is cheaper to reason about than a parallel set of `&[&Candidate]` signatures
/// that could drift from the `&[Candidate]` one.
enum Pool<'a> {
    All(&'a [Candidate]),
    Kept(Vec<Candidate>),
}

impl<'a> Pool<'a> {
    /// The candidates `skip` kept, or all of them when `skip` is absent or
    /// rejects nothing.
    fn admitted(candidates: &'a [Candidate], skip: Option<&dyn Fn(&Candidate) -> bool>) -> Self {
        let Some(skip) = skip else {
            return Self::All(candidates);
        };
        let kept: Vec<Candidate> = candidates.iter().filter(|c| !skip(c)).cloned().collect();
        if kept.len() == candidates.len() {
            Self::All(candidates)
        } else {
            Self::Kept(kept)
        }
    }

    /// The admitted candidates, as the slice every sorter takes.
    fn as_slice(&self) -> &[Candidate] {
        match self {
            Self::All(all) => all,
            Self::Kept(kept) => kept,
        }
    }
}

// ---------------------------------------------------------------------------
// lean-routing
// ---------------------------------------------------------------------------

/// `lkgp`: live pin, else [`Strategy::Priority`] ordering.
fn by_lkgp<'a>(
    session: Option<&str>,
    candidates: &'a [Candidate],
    lkgp: Option<&crate::lkgp::LkgpPins>,
    first: &'a Candidate,
) -> &'a Candidate {
    session
        .and_then(|s| lkgp.and_then(|p| p.get(s)))
        // A pin to a provider no longer in the candidate set is a config
        // change, not a reason to 500: fall through to priority.
        .and_then(|pinned| candidates.iter().find(|c| c.provider == pinned))
        .unwrap_or_else(|| by_rank(candidates, first))
}

// ---------------------------------------------------------------------------
// load-shaped
// ---------------------------------------------------------------------------

/// `weighted`: one draw over the weight total.
///
/// Cumulative rather than a rejection loop: a rejection loop spins forever if
/// every weight is zero, and the cumulative walk cannot. `Candidate::with_weight`
/// clamps `0` to `1`, so the total is at least `len`.
fn by_weight<'a>(candidates: &'a [Candidate], rr: &AtomicU64) -> &'a Candidate {
    let total: u64 = candidates.iter().map(|c| u64::from(c.weight)).sum();
    let mut ticket = splitmix(rr) % total.max(1);
    for c in candidates {
        let w = u64::from(c.weight);
        if ticket < w {
            return c;
        }
        ticket -= w;
    }
    // Unreachable: the walk consumes exactly `total` tickets. Falling back to
    // the head keeps the function total without an `unwrap`.
    &candidates[0]
}

/// `p2c`: draw two distinct, take the healthier one.
///
/// The two indices are built the reference's way — `r1 % n` and `r2 % (n-1)`
/// shifted past the first — so the pair is not uniform over unordered pairs.
/// Reproducing that is the point: a "cleaner" `(r1 % n, r2 % n)` would be a
/// different distribution, and this table exists to be comparable against the
/// thing it ports.
///
/// The *score* is the reference's too (`getP2CTargetScore`): success rate and
/// inverse latency add, a penalty subtracts, and the higher score wins. What
/// the two signals read is [`TargetLoad`] — the same two factors
/// [`Factors::load_signals`] names out of the sixteen, so the draw ranks on
/// health rather than on queue depth alone. The tiebreak stays the reference's:
/// `score(second) > score(first)`, so an exact tie keeps the *first* draw.
///
/// With nothing observed, both draws score the neutral pair and the comparison
/// collapses to the load term, which is what this function did before the
/// ledger existed — a strategy that has never been told about a provider
/// degrades to the signal it always had rather than to an error.
fn by_p2c<'a>(candidates: &'a [Candidate], rr: &AtomicU64) -> &'a Candidate {
    let n = candidates.len() as u64;
    if n < 2 {
        return &candidates[0];
    }
    let seed = splitmix(rr);
    let first = (seed % n) as usize;
    let mut second = ((seed >> 32) % (n - 1)) as usize;
    if second >= first {
        second += 1;
    }
    let (a, b) = (&candidates[first], &candidates[second]);
    let loads = TargetLoads::global();
    // The live count comes from the table, not from the candidate: the
    // candidate is built per request and knows nothing about what is running
    // right now, while the table does.
    let score = |c: &'a Candidate| loads.load(c).p2c_score(loads.in_flight(c));
    // Strict `>`, so a tie keeps `a` — the reference's `score(second) >
    // score(first) ? secondIndex : firstIndex` spelled the same way round.
    if score(b) > score(a) { b } else { a }
}

/// `least-used`: fewest requests served, then fewest in flight, then `rank`.
///
/// The first key is cumulative, which is the whole point of the variant and was
/// this function's gap: it ranked on `in_flight` alone, so a target that had
/// just drained looked identical to one that had never been used, and the combo
/// kept handing work back to whichever account it had already spent. Keyed on
/// the execution identity ([`execution_key`]) so a combo that lists one model
/// across several providers still spreads per target rather than per model
/// (#7015).
///
/// In-flight survives as the second key for the case the cumulative count cannot
/// see: two targets that have served equally and one is mid-burst right now.
/// `rank` is last, unchanged, so a config with no telemetry at all ranks exactly
/// as it did before.
fn by_least_used<'a>(candidates: &'a [Candidate], first: &'a Candidate) -> &'a Candidate {
    let loads = TargetLoads::global();
    candidates
        .iter()
        .min_by_key(|c| (loads.load(c).served, loads.in_flight(c), c.rank))
        .unwrap_or(first)
}

/// `strict-random`: uniform over *distinct providers*.
///
/// [`Strategy::Random`] draws over candidates, so two models on one provider
/// can come up back to back and the second attempt is spent re-reaching an
/// endpoint that already answered. Collapsing to providers first costs one
/// linear pass and removes that failure mode; `ar-server`'s `build_chain` does
/// it again on the way out.
///
/// `ponytail:` the reference's fuller version is a persisted deck that also
/// guarantees the last pick of cycle N is not the first of cycle N+1 and
/// reshuffles the fallback tail. That needs a per-combo deck table, which is
/// state this crate has nowhere to put — take it when a combo registry lands.
fn by_distinct_provider<'a>(candidates: &'a [Candidate], rr: &AtomicU64) -> &'a Candidate {
    let mut distinct: Vec<&Candidate> = Vec::with_capacity(candidates.len());
    for c in candidates {
        if !distinct.iter().any(|d| d.provider == c.provider) {
            distinct.push(c);
        }
    }
    // `distinct` is non-empty whenever `candidates` is, which `pick` has
    // already established, so the modulus never divides by zero.
    let n = distinct.len() as u64;
    distinct[(rr.fetch_add(1, Ordering::Relaxed) % n) as usize]
}

// ---------------------------------------------------------------------------
// quota-shaped
// ---------------------------------------------------------------------------

/// `headroom`: most free fraction of its window, descending.
///
/// A missing window scores `1.0` and therefore ranks *first* — the reference's
/// deliberate fail-open (`computeHeadroom` treats an absent saturation as
/// `util = 0`). It is the right default: no telemetry is not a constraint, and
/// sorting unknown-last would route away from every unmonitored provider, which
/// is how a fleet ends up with one provider carrying all the traffic.

# SECTION ANALYSIS-FAILOVER

# FILE: docs/22-stream-and-failover-repair.md (lines 14,189)

## Defects and their repairs

| ID | Defect | Repair | Decision |
|---|---|---|---|
| B1 | A transient failure (5xx, stall, transport, empty 2xx) cooled the **provider**, so a healthy sibling model on the same provider was skipped as "cooling". `free-stack` has two targets on one provider, so one hang left one target. | Transient failures lock `provider:model` (`LockReason::Unavailable`). The provider breaker still ticks and stays the endpoint-wide guard. | D1 |
| B2 | A stream that carried `finish_reason` but no `data: [DONE]` got an in-band `stream_error` after a complete answer. | Completion is `data: [DONE]` **or** a non-null `finish_reason` string (OpenAI dialect). | D2 |
| B3 | `[DONE]` split across two chunks was missed, so `stream_error` followed `[DONE]`. | Terminator detection runs over a carry window spanning chunk boundaries. | D2 |
| B4 | Pre-commit silence: headers wait for the first upstream byte, up to 110s per attempt. | **Not changed here.** Early commit changes the status contract (see below). | D8 |
| B5 | Retry, Failover and Abort responses carried no `Content-Type`. | JSON errors set `application/json`. | D3 |
| B6 | The in-band truncation frame was emitted without a log line. | Warn log with dialect, provider, model and relayed frame count. | D4 |
| B7 | A failover reports the last provider's status (e.g. 404) and `x-ar-fallback-attempts` counts dispatches only. | **Not changed here.** Pinned by existing contract tests; needs a decision. | D9 |
| T3 | Empty or degenerate 2xx passes as success. | Non-streaming classifier per `07-blockers.md` B2, one classified-empty failover per request. | D5 |
| T5 | Gemini non-streaming bodies reach OpenAI clients as `candidates`, with no `choices`. | Non-streaming Gemini bodies translate to the OpenAI chat envelope through `CanonicalResponse`. | D6 |
| B8 | Found while verifying T5: a non-streamed request without a `stream` field failed to encode on every non-OpenAI wire ("missing field `stream`"). `CanonicalChat.stream` had no serde default. | `#[serde(default)]`: absent means non-streaming. | D11 |
| B9 | Found while verifying T5: a Gemini stream relayed raw ends in `finishReason`, which the OpenAI completion check did not recognise, so a complete answer got a false `stream_error`. | Completion also accepts a `finishReason` string (D2). | D2 |
| B10 | Two stalls in one request exceed the router's 120s stream deadline, so the second is cut by `TimeoutLayer` and the client gets an empty 504. The same happens on multi-provider chains today. | **Ordering fixed.** The router layer and the model deadline both started at 120s, and the layer's timer started first, so the model-aware JSON 504 (`upstream_timeout`, `model_deadline`) never reached the client. The layer now outwaits the model deadline by `LAYER_GRACE` (5s). The budget itself is unchanged. | D10, D12 |
| B11 | Streamed requests wrote `latency_ms: 0` to the trace and audit rows. `UsageTee::record_obs` built its meta without a latency. | `with_latency(dispatched.elapsed())`, matching the work metric. | D12 |
| B13 | A streamed Gemini call dispatched `:generateContent`, which answers one JSON object rather than SSE, so a stream client got no frames. A Responses (`grok-cli`) reply was relayed raw to an OpenAI client. | Streamed Gemini calls take `:streamGenerateContent?alt=sse` (`ar-exec/src/url.rs`), and the Gemini, Responses and Anthropic stream events are lifted to chat chunks in `ar-translate` (`gemini_upstream.rs`, `responses_upstream.rs`, `anthropic_upstream.rs`) and re-framed in `ar-server/src/reframe.rs`. | D2 |
| B12 | A mid-stream upstream failure was logged as `error decoding response body` with no cause. | The warn lines log the error with `?`, which carries the reqwest source chain. | D12 |
| T2 | Cline stream envelope. | **Not reproduced.** The API-key cline row streams plain OpenAI SSE (44 frames, usage, `[DONE]`). The unwrap stays unimplemented until an OAuth cline session streams the envelope. | D7 |

## Decisions

**D1 — Transient failures cool the model, not the provider.** A 5xx, a
no-headers stall, a transport failure, or a classified-empty 2xx locks
`provider:model` with `LockReason::Unavailable`: base `DEFAULT_BASE_BACKOFF`,
escalating per model through `lock_model`, capped at `DEFAULT_MAX_BACKOFF`
(five minutes) so a flaky model is not locked for the thirty-minute model
ceiling. A 400 keeps its breaker exemption. Connect, DNS and TLS are not
split from stalls: a refused connection fails in milliseconds, so trying the
sibling costs nothing. Endpoint-wide protection comes from the provider
breaker (`BreakerClass::Key`, 12 consecutive failures). Multi-credential
401/403 handling and 429 throttles are unchanged.

**D2 — Completion is a terminator, not one byte pattern.** The OpenAI dialect
completes on `data: [DONE]` at a line start, or on a `finish_reason` key whose
value is a JSON string (`null` does not count). A raw-relayed Gemini stream
spells the key `finishReason`, which also counts. A `\"finish_reason\"`
inside escaped content does not match. Anthropic (`event: message_stop`) and
Responses (`response.completed`) keep their terminators, matched through the
same window. Once a terminator is seen, no truncation frame is emitted, so
nothing follows `[DONE]`.

**D3 — Errors are JSON.** Retry, Failover and Abort responses set
`content-type: application/json`. The Ollama dialect is unaffected.

**D4 — Truncation is logged.** The warn line names the dialect, the provider,
the serving model and the relayed frame count, so a real cut and a missing
terminator can be told apart in logs.

**D5 — Empty-completion classifier (B2 spec).** A non-streaming 2xx is
classified empty when its first choice has no tool call and no reasoning, and
its content is blank, or degenerate: only `<|…|>` special tokens and
punctuation, with no alphanumerics and at most three characters after
stripping. A classified-empty attempt fails over like a 502. The loop allows
one classified-empty failover per request. A second empty answer is relayed
unchanged, so an empty-but-valid answer cannot loop. The streaming arm is not
classified: the first-byte gate (MW5) only sees bytes, and a stream cannot be
failed over after it commits.

Three consequences were chosen on purpose. The failover happens only when
another target exists, so a single-target combo still relays its empty answer.
Repeat detection (the spec's "known degenerate repeat") is not implemented: it
needs a measured corpus, and the current rule covers the special-token and
punctuation shapes the register recorded. If the remaining targets are all
skipped after the empty failover, the client gets the 502, not the held empty
answer.

**D6 — Gemini bodies are translated when they are not streamed.** A Gemini
`generateContent` body with text candidates becomes an OpenAI chat completion
through `CanonicalResponse` and `to_openai`. `finishReason` maps to the
canonical reasons: `MAX_TOKENS` to `length`, the safety and recitation family
to `content_filter`, anything else to `stop`. Thought parts are left out of the
content. A body with no text candidate, or with a `functionCall` part, is not
translated and relays as it does today. Tool-call translation is
a separate gap, because the canonical response has no tool-call field yet.
The streamed Gemini path relays unchanged, as the register records.

**D7 — Cline stream unwrap stays open.** The probe on 2026-10-18 found no
envelope on the API-key cline row. Implementing an unwrap without an observed
frame shape would be guesswork, and the register already says so.

**D8 — Pre-commit silence is a contract decision, not a fix.** Headers are sent
only after the loop commits, so a stalled upstream means silence for up to
110s per attempt. Removing it means sending 200 and SSE headers before the
upstream answers, and reporting total failure in-band rather than as a 502.
That changes what existing clients see on failure. Left open for an explicit
decision. The stall itself is now bounded by D1: the sibling is tried after
one stall, and no longer skipped.

**D8 ruling, shipped v0.1.29 — the start cap is a per-provider budget.** The
110 s cap stayed, and the pre-commit silence stayed with it: a client still
sees silence, not a premature 200, and the status contract did not change.
What changed is that the cap is no longer the same number for every provider.
`provider_settings.<id>.stream_start_timeout_secs` raises it for one
provider, and the number it must be set to is that provider's own measured
time-to-first-byte.

The measurement that forced the ruling: `nvidia/z-ai/glm-5.3-flash`, direct to
nvidia, streamed, six samples on 2026-11-11 — first bytes at 173 s, 198 s,
236 s, 278 s, 287 s and 302 s, every one of them a 200. A 110 s cap does not
make that model slow, it makes it **unservable**: the router abandons the
attempt at 110 s, the upstream answers at 240 s, and the client sees a 502 at
exactly 110.0 s on both hosts. The earlier note that a lower start cap "needs
more samples first" was about lowering it, and the samples say the opposite —
this model needs a much higher one.

So the cap is now read per provider, it can only ever be **raised** (the
build-wide 110 s is the floor every provider was measured to need, so a
smaller configured number is a mistake rather than a tighter budget), and a
zero is refused at config load. A non-streamed dispatch is unaffected: it
already had the full 600 s base budget, because a whole reply legitimately
takes as long as it takes and the cap exists to stop a *silent* stream from
hanging forever.

**D10 — Two stalls outlast the stream deadline (ruled, shipped v0.1.30).** The start cap is 110s
per attempt (`ar-exec` `STREAM_START_TIMEOUT_CAP`) and the router deadline is
120s (`AR_STREAM_TIMEOUT_SECS`, default 120s everywhere). One stall fails over
in time. A second stall in the same request is cut at 120s with an empty 504.
Options, for an explicit choice: lower the per-attempt start cap, make the
router deadline longer than the chain's start budgets, or give the attempt loop
the deadline so it skips a target it cannot finish.

**The ruling: give the attempt loop the deadline, and split it.** The deadline
is now an absolute instant carried on the request (`CanonicalRequest::deadline`)
rather than a relative `tokio::time::timeout` that started its timer at the call
site, and each attempt is bounded by what is left of it. The remaining budget
is then **split across the targets still to try**, so a target that holds its
connection gets its share and is abandoned instead of eating the whole
deadline.

What forced it, measured on the VPS after the v0.1.29 deploy:
`laguna-s-2-1` answered 504 `model_deadline` at exactly 120 s, where before
that deploy it answered 200 at 111.8 s. The cause is a specific upstream:
`nvidia/poolside/laguna-xs-2.1` holds its connection rather than refusing it —
no headers in 115 s, an upstream 504 at 302 s. The old 110 s cap made the
router abandon it and reach `kilocode/nvidia/nemotron-3-ultra-550b-a55b:free`,
which answers in 1.2 s. Raising the cap to 600 s made the router wait out the
whole deadline on the dead target instead.

So the three options in the earlier text are not equally sound: **lowering the
per-attempt cap is not available any more**, because v0.1.29 made it a
per-provider measurement that goes the other way for the models that need it.
Making the router deadline longer does not help, because a longer deadline
buys the dead target more time, not the healthy one. Splitting the remaining
budget is the option that gives the fallback a budget of its own.

**Measured on 2026-10-18, direct to nvidia, three samples each, streamed:**
`z-ai/glm-5.3` sent headers in 1.37–2.09s and its first byte in 1.47–4.01s.
`z-ai/glm-5.3-flash` sent headers in 19.51–28.93s. `free-stack` lists glm-5.3
first and glm-5.3-flash second. One 110s stall on glm leaves flash 10s, which is
short of its 19–29s, so `free-stack` cannot recover from a first-target stall
under the 120s deadline. Two live probes on 2026-10-18 both returned 504 after
120s; the journal shows one glm stall at 110s.

The fix shipped for the ordering (B10). The budget is still open. **Ruling (Q4,
2026-10-18): keep the per-combo 150s for `free-stack`, and do not raise the global
120s.** The cheapest
fix with the current code is a per-combo entry in `timeouts:` for `free-stack`
(110 + 29 = 139s, so 150s covers it). The per-combo entry changes only that
combo's deadline. A lower start cap would change every provider and could cut
slow first bytes, so it needs more samples first.

**D12 — Fixes that need no decision.** The router layer outwaits the model
deadline by `LAYER_GRACE` (5s), so the model-aware JSON answer is what the
client sees. Streamed trace and audit rows carry the request's latency. Warn
lines carry the error's source chain.

**D11 — `stream` defaults to false.** `CanonicalChat.stream` is `#[serde(default)]`.
An OpenAI client that omits `stream` wants a whole reply, and every non-OpenAI
renderer now decodes it that way.

**D9 — Failover status is unchanged.** The last provider's status passes
through, and existing contract tests pin it. Changing it needs a decision on
what a model-not-found on the last target should look like to a client.

