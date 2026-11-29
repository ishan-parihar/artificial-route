# VERDICT — Hydrogen's review of the fallback/rotation architecture

**Status: 3 of Hydrogen's 5 ranked changes verified against the code. 2 are unverified
and need a decision. Hydrogen also caught 3 arithmetic errors in this pack's own
figures, all corrected.**

The pack, prompt, response and dispatch metadata are in this directory. The review
came back 39,707 chars of 45,354 bytes captured; §9 (the agentic-experience
question) is truncated mid-sentence and was **not** recoverable — the venue tab had
been reset and the browser bridge went down. Everything below is Q1–8.

## What Hydrogen got right and I verified

### 1. A multi-credential provider never cools a throttled model — VERIFIED

`charge_failure`'s `Fault::Throttled if multi => (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true)`
returns a duration but **writes nothing to any table**. The attempt loop only treats
a target as cooling when a table holds one, so the next request to the same
`provider:model` is dispatched to it again at full rate.

Test `a_multi_credential_provider_never_cools_a_throttled_model` drives four
consecutive 429s with no `Retry-After` at `nvidia/step-5-preview` with `mark_multi`
set — the recorded storm's exact shape, on the target that carried the most
throttles. `is_cooling_for` is false at the end. The same 429s on the
single-credential arm (`pgsgrove`) do lock the model. **Same inputs, opposite
outcome.**

Why it matters for the fragmented target: `nvidia/stepfun-ai/step-5-preview` is
routed to by four distinct combos on a 7-credential provider, all sharing one
`provider:model` table key. The multi arm leaves no record of *any* of it.

**My earlier hypothesis was wrong and Hydrogen said so.** I had proposed that the
throttle was charged at model scope while the limit was per-credential, so the
shared model would accumulate escalation. The opposite is true: the multi arm
charges nothing, so the shared model accumulates nothing at all. Escalation was
never the mechanism; there was nothing to escalate with.

### 2. Escalation is dead through the pre-dispatch seam — VERIFIED

`attempt_loop_capped_with_pins` calls `is_cooling_for` before dispatch. That calls
`model_cooling`, which runs `scopes.locks.retain(|_, l| l.until > now)` — deleting
the expired entry *before* `lock_model` ever reads `previous`. So a refailure after
the cooldown elapses always sees `previous == None`, `failures` restarts at 1, and
the second 429 is charged exactly like the first.

Test `escalation_is_dead_through_the_predispatch_seam` runs the router's own
sequence: `lock_model`, sleep past the cooldown, `is_cooling_for`, `lock_model`
again. Both locks come back at 50 ms. The two existing escalation tests never call
`is_cooling_for` between the two `lock_model` calls, so neither described the path
the router actually takes — and `lock_model`'s own doc comment promises "keeps
escalating instead of restarting at 1". That is the pack's clearest
comment-contradicts-code finding and Hydrogen found it first.

This is a **bug fix**, not a feature: current behaviour contradicts a stated intent.

### 3. `is_cooling_for` / `is_usable` are never wired into the candidate filter — VERIFIED

`pick_filtered` exists in `strategy.rs`, takes exactly the `skip` closure the
comment describes, and documents `Resilience::is_cooling` as its intended argument.
The only production call site, `crates/ar-server/src/config.rs:2311`, calls plain
`pick`. So the pre-dispatch seam the design describes is not connected. The comment
in `resilience.rs:549` is candid about it: "Wiring it there is the caller's edit, not
this file's."

This is what makes findings 1 and 2 load-bearing rather than theoretical: the router
has the checks and does not call them.

## What Hydrogen got right that I confirmed but did not re-measure

- **The `multi` split is invariant per process.** `mark_multi` is seeded once at boot
  from `api_keys.len() > 1` and there is no unmark, so a provider can only ever take
  one arm. Verified by reading `mark_multi`/`is_multi` and finding no removal path.
- **`Fault::Throttled if multi` skips the `.max(DEFAULT_BASE_BACKOFF)` floor** the
  single-credential arms enforce, so a `Retry-After: 0` bypasses the 3 s floor only
  on multi providers. Verified by reading the arm; both arms differ as claimed.
- **`STATE` contradicts `LIVE-CONFIG`.** `docs/29` says "one window per provider" and
  "the account half of that key does not exist here", while the live config carries
  7 nvidia keys, 6 cline, 11 kilocode. Both statements are in the pack; this is the
  subject describing an older architecture than it now runs.

## Hydrogen's ranked fixes, and what they need from you

Hydrogen's ranking, with my verification status:

| # | Change | Class | Verified | Cheap? |
|---|---|---|---|---|
| 1 | Charge consecutive-429 pressure in the multi arm (lock once strikes reach key count) | Feature | mechanism verified | **needs a call** |
| 2 | Fix `retain` so escalation survives past the cooldown | **Bug fix** | test proves it | small, contained |
| 3 | Wire `pick_filtered` + swap `priority` → `p2c` on shared stacks | Bug fix (wiring) + Feature (strategy) | call site verified | wiring small, §0 on strategy |
| 4 | Scope quota/retirement by shared pool id; surface all-keys-auth-locked | Feature | design-level only | largest, new config field |
| 5 | Populate `earliest_skipped`; stop 402 becoming client 429 retry loops | Bug fix + Feature | partial | small |

**#2 needs no §0 approval.** It fixes a doc-vs-code contradiction with no routing
behaviour change beyond making the intended escalation actually happen. Recommend
doing it.

**#3's wiring half needs no §0 approval either** — it connects a documented seam to
its documented argument. But its **strategy half** (`priority` → `p2c` on
`large-stack`/`small-stack`) is a **model add/remove/reorder-adjacent change** under
§0: it changes which target wins a race, and the config comments carry explicit
operator rules 0c/0d about lane ordering. Needs your call.

**#1 is the highest-leverage but the most opinionated.** It makes a saturated shared
model actually cool. The risk is the opposite failure: cooling a model four combos
depend on, when the real problem is that one key among seven is 429ing, would take
good targets down. Hydrogen proposes gating it on "consecutive 429s reach the
provider's key count", which is a reasonable guard, but it wants a live measurement
to validate. Needs your call.

**#4 and #5** are real but are a config change and a status-code change
respectively; both touch client-visible behaviour. Defer.

## The figures, corrected

Hydrogen caught three errors in the pack I built:

1. **The live rate was wrong by 9x.** I printed 0.50 throttles/min while printing
   270/h in the same row. 3 over 40 s is 4.50/min. The storm is a factor of **16.7**
   above live, not 150.
2. **The storm's per-target split does not sum.** 1,289 + 966 = 2,255 against a
   printed total of 2,256, and §3's 2,426 429 lines exceed §1's total by 170. The
   earlier reading of the same text recorded 2,251 + 966. The per-target split is
   **not reproducible** and I have marked it so; nothing in the review turns on it.
3. **My Q2 to Hydrogen was misleading.** I asked whether the failure count grows
   past 2, having computed an arithmetic that said it might stall. It does not stall
   in isolation — it escalates 120→240→960→cap. The real defect is #2 above, which
   is a different mechanism than I framed.

These are all corrected in `MEASURED-2026-11-29.md`, and the corrections are recorded
in the file so a later reader sees what was wrong rather than a silent fix.

## What I would do next

1. Fix #2 now (no approval needed, contained, bug fix).
2. Wire #3's `pick_filtered` call (no approval needed) but **leave `priority` in
   place** until you decide on the strategy question.
3. Measure before #1: add a per-`provider:model` 429 counter to `/metrics`, run a
   week, and see whether the 429s follow a key or a model. That measurement decides
   whether #1 is right, and it is cheap.

The one thing I would not do is ship any of the five on the strength of the review
alone. Hydrogen's reasoning is sound and its two strongest claims are now backed by
tests I wrote, but three of the five change which target answers a request, and
that is §0 territory.
## What landed (2026-11-29, commits `563e019` → `2d25d2b`)

All five ranked fixes are implemented, each with a test that fails without it.

| Fix | Commit | What it does |
| --- | --- | --- |
| #1 multi-pool strikes | `07aa07e` | A multi-credential provider's 429s count to `strikes`/`key_counts`; the model is charged once every key has refused, or immediately on `Retry-After`. |
| #2 pre-dispatch seam | `563e019` | `retain(|_, l| !l.spent(now, lock_window))` instead of `l.until > now`, so an expired-but-escalating entry survives and `failures` stops restarting at 1. |
| #3 filter the chain | `563e019` | `pick_filtered` gated on `is_cooling_for \|\| !is_usable`, applied to the *candidate slice* because `build_chain` rebuilds from its input. |
| #5 honest headers | `fcc1c1c` | An open breaker reports its reset window as `earliest_skipped`; a spent quota answers 402 with `ratelimit-reset` and **no** `Retry-After`, which was a promise a top-up does not keep. |
| #4 shared billing pool | `2d25d2b` | `ProviderConfig::key_names` + `Resilience::mark_pool`/`pool_members`/`lock_pool_models`; a spent allowance now cools every alias over the same credential. |

Not shipped, still needing §0 or a measurement:
- `priority` → `p2c` on `large-stack`/`small-stack` (changes which target wins a race).
- A per-`provider:model` 429 counter in `/metrics`, to measure whether fix #1's
  threshold is right before trusting it.
- `axe-smoke-warmer`'s cadence and model choice.
- Three dead-credential items: a fresh kilocode key, a cline top-up, and 4 groq keys.

One bug found while implementing #4, worth recording because it reproduces the
overrun's exact shape: `pool_members` early-returned `[self]` for the *naming*
member, because a pool is named after one of its members and `pool_of` therefore
reports the provider's own id. That alias is the one a priority chain reaches
first, so the defect survived on the target most likely to be dispatched. Fixed in
`2d25d2b`; `three_aliases_over_one_credential_form_one_pool` fails without it.
