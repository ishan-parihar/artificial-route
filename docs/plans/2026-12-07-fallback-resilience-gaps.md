# Fallback resilience gaps: plan

**Status: planned 2026-12-07; no code changed.**
Measured against the live `large-stack` lane on local + edge-node while
investigating the 2026-12-06 `422 all providers failed` incident (v0.1.39
deployed). The chain itself worked — all five targets were tried and the
credential rollback rotated cline's keys — but four structural gaps decided
how much of the lane's real capacity was reachable.

## What is already true (do not re-litigate)

- Two-pronged fallback shipped: per-target credential rollback on
  401/402/403/429 (`is_credential_refusal`, `crates/ar-route/src/attempt.rs:852`)
  bounded by the pool size at dispatch, then model-level failover under
  `max_attempts: 5` on the two 5-target lanes.
- Chain exhaustion answers service-level 503/429 (B2 ruled, v0.1.39).
- `pick_key` (`crates/ar-server/src/exec.rs:644`) chooses the least-loaded
  unblocked `KeySlot`; `usable_credentials` counts the same `blocked_until`
  window, so the loop's budget and the executor's choice cannot disagree.
- `note_key_result` (`exec.rs:739`) deliberately charges only 429 (throttle
  backoff) and 401/403 (auth lockout) to a key; its doc states "a 5xx is the
  endpoint's fault".
- `breaker_fault` (`attempt.rs:835`) ticks the provider breaker on
  401/403/408/5xx — request-shaped 4xx (incl. 422) never open a provider.
- `first_byte_window` exists on `AttemptResilience` (`attempt.rs:98`) and is
  honoured by `gate_first_byte` for streamed 2xx — but the only value it ever
  takes is the built-in `FIRST_BYTE_WINDOW = 10s`; `Policy.resilience` is
  `AttemptResilience::full()` hardcoded (`crates/ar-server/src/config.rs:579`)
  with no YAML surface.
- `provider_settings.<id>.stream_start_timeout_secs` is a different,
  executor-side budget (time until upstream response headers), already live.

## The gaps

### G1 — capacity failures never reach the credential pool (ROUTE-12)

`large-stack`'s nvidia targets failed on **503 queue-full, 502
empty-completion, and a transient 422** — none of which is in
`is_credential_refusal`, so the 7-key nvidia pool was never rolled. This is
the lane's biggest measured waste: positions 1 and 5 carry 14 key-slots of
capacity that a per-account 503 could have absorbed.

Widening the classifier alone is **not sufficient**: `note_key_result`
ignores 5xx, so the failed key stays unblocked and `pick_key` can re-pick
the same credential — a sibling re-ask that buys nothing. The fix has two
halves that must ship together:

1. `attempt.rs`: a second predicate, e.g. `is_capacity_refusal(status)`
   covering 5xx (the `breaker_fault` half, `status >= 500`; 408 evaluated
   separately — it is endpoint-slowness, not obviously per-account), OR'd
   into the re-ask condition at `attempt.rs:1797` alongside
   `is_credential_refusal`. Still bounded by `credential_budget`, still not
   spending `tried`/the attempt cap.
2. `exec.rs`: `note_key_result` charges a **short capacity strike** —
   `blocked_until = now + min(retry_after, KEY_CAPACITY_CAP)` with a new
   `KEY_CAPACITY` base (~30–60 s, tune against nvidia's observed queue
   windows) — for those statuses. This overrides the "5xx is the endpoint's
   fault" rule *only at key granularity*: the provider breaker still ticks
   via `breaker_fault` unchanged, so a genuinely endpoint-wide outage opens
   the breaker as before, while per-account capacity rotates siblings first.

402 already sits in `is_credential_refusal` but is absent from
`note_key_result`'s match — verify whether a spent-allowance 402 blocks the
key today; if not, that is the same class of bug and folds into this item.

**Not included:** 422 stays out. Per the D19 doctrine it is request-shaped
(content-safety screening); the transient inkling 422 already fails over at
model level, and rotating keys on it would re-spend a verdict on the
request. Revisit only with evidence a provider returns per-account 422s.

### G2 — `max_ttft_ms` and `objective` are dead YAML keys (ROUTE-13)

`combos[].objective` and `combos[].max_ttft_ms` appear in the live config
(three lanes) but exist in **no struct** — `Combo`/`Wire` in
`crates/ar-config/src/lib.rs:527-672` and `RouteCombo` in
`crates/ar-server/src/config.rs` have no such fields, and serde ignores
unknown keys. The config reads as if a 10 s TTFT guard and a quality/speed
objective are in force; neither is. (`max_ttft_ms`/`lane` are named in the
field-parity test comment at `config.rs:3934` as the historical example of
exactly this defect.)

Two different fates:

- **`max_ttft_ms` → implement for real.** It maps onto machinery that
  already exists: `AttemptResilience.first_byte_window` /
  `gate_first_byte`. Add `max_ttft_ms: Option<u32>` to `Combo` + `Wire` +
  `RouteCombo` (the parity test enforces the shared column set), then in
  `routes.rs` (~1123, where `attempt_loop_full` receives
  `state.config.resilience`) clone the resilience and set
  `first_byte_window` from the resolved combo when present. Semantics to
  document: it bounds **streamed** 2xx first-byte only; non-stream attempts
  are already bounded by the deadline split and
  `stream_start_timeout_secs`. A per-combo value below 10 s also lowers the
  blind-commit floor for slow heads like kimi (bench: ~97 s TTFT) — that is
  the intended effect, and `max_attempts` already pays for the extra
  dispatches.
  - *Stretch (phase 2, separate commit):* OmniRoute's `predictiveTtftMs`
    skips a target whose measured average latency exceeds the budget before
    dispatch. aroute already records `latency_ewma_ms` per key
    (`exec.rs:725`) and per-target load (`docs/29` D1b); a combo-level
    "skip if EWMA > max_ttft_ms" is the same feature one layer earlier.
    Only if phase 1 proves insufficient.
- **`objective` → remove, do not implement.** No OmniRoute analog exists
  (grepped `open-sse/services/combo*`, `src/shared/`), and no semantics
  were ever defined for it — `strategy: priority` already *is* the
  ordering. Strip it from `~/.config/ar/config.yaml` on both hosts and the
  canonical combos snapshot.
- **Guard against recurrence:** add a `doctor` (or `configure`) check that
  names combo keys outside the known `Combo`/`ComboStep` field set, so the
  next invented key is a loud warning instead of a silent no-op.
  `deny_unknown_fields` on `Wire` is **rejected**: it breaks forward
  compatibility (a newer config on an older binary must still load) and the
  codebase deliberately tolerates unknown fields (`ar_config::Config` has
  none — see the D13 note).

### G3 — tokenharbor is a single-account target (ROUTE-14, ops)

`providers[id=tokenharbor]` has `key:` and **no `keys:` list** — one
credential against a daily free allowance that was exhausted 2026-12-06
until ~Dec 8 16:09 UTC. When it dies, the chain silently runs four
effective targets. Code cannot fix this; the options are operator-owned:

- Add `AR_KEY_TOKENHARBOR_2..N` to `ar.env` (both hosts) + a `keys:` list on
  the provider row — the credential rollback then works as designed.
- Or demote the target to `pool:` bench status so it only serves after the
  priority targets refuse.
- Or accept it as a burst-only slot.

Config-only change; rides the same `combos-guard` snapshot + restart
procedure as any lane edit. Needs the operator to supply accounts.

### G4 — lane decorrelation and the free-tier floor (ROUTE-15, ops decision)

- nvidia occupies positions 1 **and** 5 — one provider bad window brackets
  the chain (observed 2026-12-06: kimi 503s while inkling flapped 422).
- Every target is free-tier quota-bound; there is no paid floor.
- Candidate reinforcement already proven in `small-stack`:
  `experiential-labs/gpt-6-luna` and `experiential-labs/deepseek-v4.1-flash`
  (healthy 200s in 1–5 s, different provider family). The operator declined
  this on 2026-12-06; it stays available.
- Any lane edit requires `stack-lanes bench` evidence first and explicit
  operator approval (router-ops §0). This item is a **decision record**,
  not a code change — the plan's job is to keep the option costed.

## Order of work

1. **ROUTE-12** (code): capacity-refusal rotation — attempt classifier +
   key-slot capacity strike, tests on the `Pooled` double, clippy.
2. **ROUTE-13** (code): `max_ttft_ms` field end-to-end + `objective` strip +
   doctor unknown-key warning; config edits on both hosts + canonical
   snapshot.
3. One release (v0.1.40) carrying both, deployed to local + edge-node with
   the usual checksum-verified path; live probes on `large-stack`.
4. **ROUTE-14 / ROUTE-15** (ops, operator): tokenharbor accounts or demotion;
   lane decorrelation ruling. Independent of the release — config-only.

## Verification

- Unit: `Pooled` executor returning 503 rotates to a sibling key and still
  reaches the next model when the pool exhausts; single-key provider
  unchanged; breaker still ticks on 5xx; `max_ttft_ms` parses, round-trips,
  and a sub-10s value fails a stalled stream over.
- Gates: `cargo test --release --locked`, `cargo clippy --all-targets
  --all-features --locked -- -D warnings`.
- Live: `large-stack` probe during an nvidia bad window should show
  `attempt=2` on a credential retry rather than an immediate model hop;
  `x-ar-decision` attempts count unchanged for healthy lanes.
