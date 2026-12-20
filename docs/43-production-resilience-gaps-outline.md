# 43 — Production resilience gaps: outline (2026-12-20)

Status: **executed 2026-12-20** — all six gaps shipped as ROUTE-25
(TODO.md); ops half (`mistral-1t` repoint) deployed. Evidence gathered live
on both hosts.

Trigger: operator report — "streaming is still not efficacious … despite
comprehensive fallback mechanisms, resilience is not showing up in
production", with the client-visible error

```
model: mistral-1t  status: 503  "every provider in the chain is cooling down"
endpoint: https://aroute.redacted-user.com/v1/chat/completions
```

plus a general complaint about delayed response-generation timing.

## Evidence (all measured 2026-12-20, edge-node journal + /v1/status + live probes)

### E1 — `mistral-1t` is a published combo on a retired model

`mistral-1t` is a **single-target priority combo** →
`nvidia/mistralai/mistral-large-4-1t-a52b`. That model is already recorded
in router-ops `model-relevance.md` as "Broken (Timeout / Stall) — must be
evicted". On 2026-12-20 02:07 UTC nvidia answered **410 Gone**; the attempt
classifier retired the model (`retired_models:
["mistralai/mistral-large-4-1t-a52b"]` on edge-node `/v1/status`). The combo
still exists in `config.yaml`, `/v1/models`, and every harness model list.
Every request to it now gets **503 "every provider in the chain is cooling
down"** — a misleading message: nothing is cooling, the only leg is
*retired permanently*. The client cannot distinguish transient throttle
from permanent death, so it retries forever.

### E2 — Resilience state diverges per host

The same `/v1/status` on the local host shows
`retired_models: []` for nvidia. Retirement, breakers, coolings and locks
are in-memory per process. Local and edge-node therefore disagree about
whether `mistral-large-4-1t-a52b` can serve — the same request behaves
differently depending on which router answers. (Acceptable for breakers;
questionable for *retirement*, which is a fact about the upstream, not a
local statistic.)

### E3 — A 422 storm locked healthy legs for everyone (the big one)

edge-node journal, 13:01–13:06 UTC: real agentic traffic drew repeated
`status=422` on **both** `mistral/mistral-5-flash` (attempt 1) and
`nvidia/inkling-2-small` (attempt 2), while
`kilocode/prime-intellect/intellect-4:free` drew 429s. The 422s charged
`lock_model(Unavailable)` with the escalating backoff — observed
`cooldown_ms` doubling 3s → 6s → 12s → 24s → 48s → **96s** per model.

Code intent (`ar-route/src/attempt.rs` ~L1080): a 422 is "a verdict on
*this request*" — deliberately kept out of the provider breaker. But the
model lockout it *does* charge is **model-global**: one client's bad
payload cools the model for all traffic. If the 422 is request-shaped
(unsupported param, context overflow, content policy), *every* agentic
request with that shape will 422 on that leg, re-lock it, and escalate —
a self-inflicted `chain_throttled` that looks exactly like "resilience not
working". The minimal probes we run (hello-world, small tools payload)
return 200, so health checks say green while production shape fails.

**The 422 body was never captured** — the journal logs only
`status=422 classifier_rule="http_status"`. Root cause of *which* field
upstream rejected is currently undiagnosable. That is itself a gap (G1).

### E4 — Dead-by-hang legs have no per-leg deadline on priority combos

`mistral-1t` (and every single-target priority combo) declares no
`max_ttft_ms`. `AR_STREAM_TIMEOUT_SECS` gives it 330s. A dead-by-hang
upstream (accepts, sends zero bytes — the measured nvidia failure mode)
therefore stalls a client for up to **5.5 minutes** before the router
even classifies the attempt as failed. On `large-stack` the 60s
`max_ttft_ms` bounds each leg, but with several dead-by-hang legs and
`max_attempts: 5` the worst case is still ~5 × 60s of serial silence
before `chain_throttled` — the "delayed response generation timing" the
operator felt. Fail-fast exists (cooling legs are skipped before
dispatch) but only *after* the first request has already paid the stall.

### E5 — Mid-stream model failover produces stitched streams

Observed live on edge-node during this investigation: an SSE stream
served `model: mistral-5-flash` reasoning deltas, emitted `keepalive`
chunks, then continued with `model: thinkingmachines/inkling-2-small`
chunks — `continue_on_cut: [nvidia]` resumed the cut reply on the next
chain leg. For agentic traffic this is dangerous: tool-call JSON and
`reasoning_content` formats differ per model, the `model` field changes
mid-stream (SDK accounting/attribution breaks), and a half-written
`tool_calls` arguments blob can be completed by a different model's
dialect. Resilience that corrupts the payload is not resilience.

### E6 — Minor: stale env surface

`AR_STREAM_TIMEOUT_SECS` still names `fast-quality` and several retired
combos/models; harmless but rots the "measured surface" story.

## Gaps → fixes (architecture level)

### G1 — Upstream error bodies are not observable (blocks everything else)

The attempt path logs `status` + `classifier_rule` and discards the body.
Without the body, 422-vs-429-vs-410 classification is guesswork.

- **Fix**: on failover-worthy statuses (4xx/5xx), log a bounded,
  secret-free slice of the upstream error body (first ~512 bytes,
  keys/tokens redacted) at WARN alongside the existing line. Optionally
  persist to the failures table so `lane-health`/post-hoc analysis can
  query it. This is the prerequisite for G2 and for ever diagnosing E3.

### G2 — Request-shaped 4xx convicts the whole model

`Fault::Transient` → `lock_model` treats 422 like a transient upstream
fault. A 422 that names a *parameter* or *context length* is a verdict on
the request, and re-asking the same model with the same shape will 422
again — while the lockout punishes unrelated traffic.

- **Fix (pick one, recommend A+B)**:
  - **A. Body-aware classification**: parse the 422 body; if it names a
    request field (`param`, `context`, `max_tokens`, content-policy),
    classify as `request_rejected` — return the 4xx to the client
    *without* locking the model, and without spending failover attempts
    on legs that will reject identically. If the body instead indicates
    model-level unavailability, keep today's lockout.
  - **B. Shape-aware locking**: key the lockout by
    `(provider, model, shape-class)` rather than `(provider, model)` —
    expensive; only if A proves insufficient.
  - Also extend the existing 400 "downgrade retry" (strip unsupported
    params, re-ask once) to 422s whose body names a strippable field —
    turns a dead leg into a served request instead of a lockout.

### G3 — Retired models leave landmines in the published surface

A combo whose every leg is retired still appears in `/v1/models` and
harness lists; clients pin it and eat a misleading 503.

- **Fix**:
  - `/v1/status` (and ideally `/v1/models` entries) expose per-combo
    dispatchability: `dispatchable: false, reason: retired|all_cooling`
    so harnesses and `lane-health` can see a dead lane before clients do.
  - The chain-exhausted error body distinguishes **cooling** (retryable,
    `cooldowns[]` + `Retry-After`) from **retired/unavailable**
    (permanent — new `error.class`, e.g. `unavailable_permanent`, so
    harnesses fail over client-side instead of retrying).
  - `lane-health`/`combos-guard`/`doctor` flag any published combo with
    zero dispatchable legs — a single-target combo on a retired model
    should page, not silently 503.
  - Operator action (not code): `mistral-1t` needs a ruling — repoint to
    `mistral/mistral-large-latest` or remove the combo and its harness
    entries.

### G4 — No per-leg first-byte deadline on combos without `max_ttft_ms`

Priority/single-target combos inherit only `AR_STREAM_TIMEOUT_SECS`
(120–600s). A dead-by-hang leg stalls that whole window.

- **Fix**: a default first-byte (headers-or-first-chunk) deadline for
  every attempt, independent of `max_ttft_ms` — e.g. 20–30s — after
  which the attempt is classified dead-by-hang and fails over. Keep
  `max_ttft_ms` as the *quality* budget (slow-but-alive models like
  kimi's 87s reasoning TTFT must not be killed by the hang guard — the
  two deadlines measure different things: silence vs slowness). Tune:
  hang guard ≈ "no bytes at all", TTFT budget ≈ "first content byte".

### G5 — Mid-stream failover policy for agentic traffic

`continue_on_cut` resumes cut streams on the next leg, switching models
mid-reply (E5). Unsafe when the stream carries `tool_calls` or when
clients attribute usage by `model`.

- **Fix**: gate cut-resume on request shape — disable when the request
  carries `tools`/`tool_choice` (agentic), or when reasoning fields are
  in flight; keep it for plain chat. Alternative: pin the response
  `model` field to the first server and mark the handoff with an
  in-band marker clients can detect. Decide per operator; the unsafe
  default is today's.

### G6 — Resilience durability (lower priority)

Retirement is an upstream *fact*; re-learning it after every restart
wastes attempts and re-trips locks. Persist `retired_models` (and
optionally long cooldowns) to a small state file under the config dir,
loaded at boot. Cross-host sharing is probably unnecessary — the public
endpoint is edge-node-only — but document the divergence (E2) so nobody
reads local `/v1/status` as production truth.

## Suggested order

1. **G1** (observability) — small, unblocks diagnosis of E3 and every
   future upstream weirdness.
2. **G3 ops half** — repoint/remove `mistral-1t` now (config-only,
   unblocks the reported 503 immediately); code half (dispatchability
   surface + error classes) next.
3. **G2** — once G1 shows what the 422s actually are, classify
   accordingly; likely the single biggest production-resilience win.
4. **G4** — hang guard; pure win for the "delayed timing" complaint.
5. **G5/G6** — policy + durability, after the above land.

## Explicitly not gaps (verified working)

- `chain_throttled` fail-fast on cooling legs works — the 503s in E1/E3
  are the mechanism doing its job on a depleted chain, not a router bug.
- p2c failover, per-key credential rotation, OAuth refresh (cline),
  envelope unwrap, and `error.class` body mirroring all verified live
  this week.
- The 2026-12-20 lane reseat (mistral-5-flash → inkling-2-small →
  intellect-4:free → qwen4-35b-a3b) is deployed and serving on both
  hosts; E3 happened *despite* it, which is exactly why G2 matters.
