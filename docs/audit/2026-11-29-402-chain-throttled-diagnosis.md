# Execution record 4 — the 402 chain_throttled diagnosis, 2026-11-29

Status: **root cause proven, nothing changed in code or config.** This record
exists to correct a hypothesis that was stated with more confidence than the
evidence supported, and to leave the measurement behind it.

No lane was reordered and no model was added or removed (§0 untouched). Two
throwaway diagnostic tests that had never been committed were removed from the
working tree; the file is now byte-identical to `024f516`.

---

## 1. The question

The edge-node's aroute answered `402 every provider in the chain has exhausted its
quota` for `gpt-6-luna` and `deepseek-v4.1-flash`, with observed cooldowns near
**74 525 000 ms** — about 20.7 hours. Local probes against the same models
returned a flat 60 s. The same binary, the same `config.yaml` (sha256
`aa14836b…`, 0 lines of drift).

74 525 s is close to but not equal to a timed backoff, a UTC day, and a
12-hour window. The first hypothesis was that a local budget guard — a
`free.rs`/`freeBudgets.json` allowance check — was producing a
`QuotaExhausted` class lock inside the router.

**That hypothesis was wrong.** There is no such guard on the dispatch path.
Searching the workspace for it returns nothing: `free.rs` is a *catalogue*
(489 rows of published per-model allowances) that feeds `usable_monthly_tokens`
and the visibility filter. It never locks anything. The 402 was not a
consequence of a local pool, either.

---

## 2. What the measurement actually shows

Experiential-labs enforces **two** independent limits on the one credential the
provider entry names (`openai-compatible-chat-f63e4c1e…`, one key shared by
`experiential-labs`, `exp-alpha` and `exp-beta`), and they send
*different bodies* with *different windows*:

| Limit | Body prefix | `Retry-After` | aroute charges |
|---|---|---|---|
| Free allowance, 10 requests/minute | `class_rate_limit: Free allowance of 10 requests/minute` | `60` | 60 s, `quota=false` |
| Free capacity variant | `class_rate_limit: Free core funding is unavailable` | `60` | 60 s, `quota=false` |
| **1M input+output tokens per UTC day** | `org_token_rate_limit_day: Free core models share 1000000 input + output tokens per UTC day` | **seconds to 00:00 UTC** | that window, `quota=false` |

The day-cap body was captured live (20 parallel 40k-token requests at
`deepseek-v4.1-flash`; the second request 429s):

```
retry-after: 72392          <- 03:53:28 UTC, i.e. exactly to midnight
{"error":{"message":"org_token_rate_limit_day: Free core models share
1000000 input + output tokens per UTC day. Enable Keep going on credits to
continue, or wait for the reset. Retry after 00:00 UTC. ..."}}
```

The edge-node log line at `03:17:54` read `cooldown_ms=74525000`, and
74 525 s = 86 400 − (3×3600 + 17×60 + 54). **EL sent that number; aroute
recorded it.** Both limits classify as `Fault::Throttled`, because *neither*
body carries any of the eleven `QUOTA_EXHAUSTED_SIGNALS` strings — so this is
not a quota misclassification, which is why the local probe and the deployed
router disagreed only on *which* limit was hit.

This is the same code path the unit test
`a_quota_429_with_a_retry_after_takes_that_window_not_the_day` already covers,
arrived at through the throttle arm instead of the quota arm: an
upstream-stated window is used verbatim, never escalated, because
`lock_model_exact` is non-escalating by design.

---

## 3. Why the local probe said 60 s and the edge-node said 20.7 h

Not a code difference. A **volume and shape** difference:

* Local probe: 8 tiny `hi` requests with `max_tokens: 8`. Every one stayed under
  10 req/min and far under the token pool. Only the RPM arm could fire.
* Edge-node: `axe smoke` runs a 48-manifest sweep every 10 minutes (confirmed
  live via `pgrep -af "axe smoke"`), and requests routed through the
  `quick-stack` combo. `quick-stack`'s first target is
  `kilocode/nvidia/nemotron-3.5-super-vl:free`, whose 11 keys are all
  `401 INVALID_TOKEN`, so each request pays one auth lockout before the chain
  reaches EL. The day-cap arm is the one that fires on that load shape.

The `axe smoke` traffic is the dominant consumer: 18 nemotron requests in a
35-second sample, 100% `nvidia/nemotron-3.5-super-vl:free`.

---

## 4. The real dead combos (unchanged, for the operator)

AR-2's `402` was honest. These are §0 decisions and were left as config
comments rather than edits:

| Provider | State | Evidence |
|---|---|---|
| `kilocode` | 11/11 keys `401 INVALID_TOKEN` | `ApiKey`, no OAuth; browseros-neo cannot mint a key and the JSON-RPC bridge to `127.0.0.1:9210/mcp` holds no saved credential. Needs a fresh key. |
| `cline` | 6/6 keys `402 insufficient_credits` | Needs a top-up. |
| `groq` | 4/10 keys `400 organization_restricted`, permanently | Needs account support. Fixed in `024f516`: this body now classifies as a terminal account refusal instead of a `Transient` re-dispatch loop. |

---

## 5. What reduces the EL burn without a lane edit

Reducing the EL draw means reducing the *traffic that reaches it*, not changing
the classification, which is already correct:

1. `axe-smoke-warmer` runs every 10 minutes and its manifests are re-verified
   with a 690 s cache TTL. Lowering the cadence, or pointing the warmer at a
   cheaper combo than `quick-stack`, removes the dominant consumer. This is an
   operator decision on the organism's schedule, not a router-ops lane edit.
2. `quick-stack`'s head target is a dead kilocode key, so every request pays a
   failed first attempt before the chain moves. That is the same fact §4 names.

Neither is a code change; both are recorded here so the next person does not
re-derive them from the cooldown aritithmetic.

---

## 6. Verification

```
321 passed   cargo test -p ar-route --lib     (zz_diag tests removed)
598 passed   cargo test -p ar-server --lib
clippy clean cargo clippy -p ar-route -p ar-server --all-targets
git status   clean; HEAD is 024f516
```

Working tree scratch removed: the echo server on `127.0.0.1:18999`, the
throwaway aroute on 18998, and `/tmp/echo_config.yaml`.