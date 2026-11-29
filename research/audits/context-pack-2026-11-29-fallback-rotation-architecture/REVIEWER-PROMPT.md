You are auditing a live LLM meta-proxy ("aroute") that routes one inbound request
across a fallback chain of provider/model targets. It is running in production on
two hosts. You have no session history; the pack below is the only evidence.

**Treat every claim in the pack as a CLAIM TO AUDIT, not as ground truth.** Where the
pack does not settle a question, say `not in evidence` — do not fill the gap with a
plausible design.

# THE MEASURED PROBLEM THIS PACK EXISTS TO EXPLAIN

Read `# SECTION MEASURED §6` before anything else. The storm figures in §1–5 of that
section are a recorded observation from a log text that is no longer recoverable
(aroute's stdout is bound to a pty; there is no journal, no file, no scrollback) and
that was **not** re-verified. The live counters re-measured today say the storm is
over by a factor of about 150. So the figures below are **hypotheses about what
happened**, not measurements of what is happening now.

Your job is not to explain the storm. It is to say **which parts of this design would
still be wrong if the load stayed at the live rate in §6** — 0.5 throttles/min, 37.5%
of upstream attempts returning 429, 2 requests/min. A defect that only exists at
75/min is not a defect this code has; a defect that exists at 2/min is.

One figure survives re-verification and is the most load-bearing thing in the pack:
`# SECTION LIVE-CONFIG §3` computes, from the config aroute actually loaded, that
`nvidia/stepfun-ai/step-5-preview` — the target that carried the most recorded
throttles — is routed to by **four distinct combos** on a provider holding **7
credentials**, all under **one** `provider:model` key. Judge the charging scope against
that, not against the storm.

The recorded figures, for the record:

From the production log text on one host, over a 30-minute block (see §1–5):

- **2,256** upstream `429` responses, distributed across only **two** targets:
  `nvidia/stepfun-ai/step-5-preview` (1,289) and
  `cline/baidu/ernie-5.5-flash-preview:free` (966).
- Exactly **two** targets dispatch per request on average (1,624 lines `attempt=1`,
  1,112 lines `attempt=2`). **Zero** lines `attempt=3`, `4` or `5`.
- **2,422 of 2,426** 429 lines carry `cooldown_ms=3000` — i.e. the upstream sent
  **no `Retry-After` header**.
- **555** requests were refused without any round trip:
  `all 11 credentials for kilocode are in auth lockout`.
- A direct, parallel, 20-request probe of `nvidia/stepfun-ai/step-5-preview` from
  the same host, at the same time, returned **20/20 HTTP 200**.

The combination is the anomaly: the upstream is demonstrably healthy (20/20) while
the router reports 2,256 throttles on it, and **every** 429 takes the same flat 3 s
cooldown.

Read `# SECTION LAW-CHARGE` and `# SECTION LAW-MULTI` together first. The operator's
hypothesis, which you should test rather than assume: the throttle is charged at the
**model** scope while the limit is actually **per-credential / per-account**, and a
model shared across many combos therefore never accumulates the failure count its
own escalation window would need.

# YOUR QUESTIONS

**Questions 1–3 are pack-only. The pack is the only admissible evidence.**
If it does not settle one, say `not in evidence`.

1. **Scope.** For a multi-credential provider, `Fault::Throttled if multi` returns
   `(retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true)` and **charges nothing to any
   table**. Trace what that means for the *next* request to the same
   `provider:model`. Is the 3 s cooldown observed in production consistent with that
   arm, or does the `lock_model_exact` / `lock_model` path elsewhere explain it? Name
   the exact arm and the exact line.

2. **Escalation.** `lock_model` escalates by `failures`, and `failures` is computed as
   `previous.failures + 1` only when `now - last_failure <= lock_window + p.applied`
   (`# SECTION LAW-ESCALATION`). Do the arithmetic and settle whether the count grows.
   Note two things that cut opposite ways: `last_failure` is reset to `now` on every
   successful insert, so the window is `1800s + applied` and widens as `applied`
   doubles; but `applied` is capped, and the whole path is **only** reached by the
   single-credential arm — for a multi-credential provider the throttle never enters
   `lock_model` at all. So the question is not whether escalation works in isolation
   (it does, 120 -> 240 -> 480 -> 960 -> cap), but **which providers can ever use it**,
   and whether `step-5-preview` — a multi-credential target — is one of them.

3. **The walk.** `# SECTION LAW-LOOP` skips a cooling target without spending an
   attempt. With `attempt=1` and `attempt=2` observed and nothing beyond, **how many
   distinct targets were actually dispatched per request?** Is the chain failing over,
   or is it succeeding on the second target? The pack cannot answer this alone if the
   answer depends on state the pack does not carry — say which.

**Questions 4–6 are open to outside sources.** Every finding that rests on a source
must carry the **URL inline in the sentence that makes the claim**, and the date you
read it. A finding without a URL is an assumption; label it one. Prefer primary
sources over a page quoting one.

4. **The reference architecture.** The pack's comments cite a reference gateway
   (`accountFallback.ts`, `connectionCooldown.ts`, `recordModelLockoutFailure`,
   `getScaledCooldown`, models.dev-style catalogs). How does that reference scope a
   **rate limit** — is it per model, per account, per provider, or keyed on an
   `executionKey` combining all three? What does this port lose by scoping on
   `provider:model` alone? `# SECTION STATE` says the quota signal is "one window per
   provider, not per model or per account" — confirm or refute that against the
   reference.

5. **What production-grade routers do here.** What is the standard shape for
   distinguishing "this credential is throttled" from "this model is throttled" when
   one provider holds many keys and serves many models? Name at least two concrete
   mechanisms (e.g. token-bucket per credential, per-model concurrency cap, weighted
   fair queuing, AIMD) and say which is cheapest to retrofit onto the code in
   `LAW-CHARGE` without a rewrite.

6. **Whether the fallback chain is doing its job at all.** Given the numbers above,
   is a 5-target `priority` chain with a 3-attempt default (`# SECTION STATE`,
   `# SECTION LAW-LOOP`) the right instrument for the observed load, or is the chain
   itself the fragmenting layer? Be specific about what a *better* instrument would
   measure.

# WHAT TO DELIVER

For each finding, say which it is: **from the pack** (name the `# SECTION` and the
line), **from a cited source** (give the URL), **my own inference**, or
**not in evidence**.

Then rank, most-leverage first, **at most five** changes that would remove the
measured anomaly. For each:

- the **exact arm or function** it changes, quoted from the pack,
- the **minimum** edit — one condition, one scope key, one new field, not a redesign,
- the **one measurement** that would prove it worked (state the before-value from the
  numbers above),
- whether it is a **bug fix** (current behaviour contradicts a stated intent in the
  pack) or a **feature** (the intent itself is wrong).

Then answer, in one paragraph each:

7. **Redundancy.** Is anything in `LAW-CHARGE`'s arm structure dead or duplicated?
   Check specifically whether `Fault::Throttled if multi` and the single-credential
   `Fault::Throttled` arm can ever both be reached for the same provider across a
   process's lifetime, given `# SECTION LAW-MULTI` seeds from `api_keys.len() > 1`.
8. **Integration gaps.** `# SECTION STATE` names `cached_prefix_tokens` always 0 and
   the coarse quota signal as the two honest gaps. Are there **others** the pack's own
   text implies but never names? Look at what `# SECTION ANALYSIS`'s strategies read
   versus what the config supplies.
9. **The agentic-experience question.** For an *agent* client (one that retries, that
   cannot read a dashboard, and that pays for every wasted round trip), what does this
   architecture get wrong that it does not get wrong for a human watching a spinner?
   Be concrete: name the status code, the header, and the retry interval the agent
   should receive and does not.

Do not restate the pack's framing back to me. If you agree with a claim in the pack,
say which line proves it. If the pack's own comments contradict its own code, that is
your most valuable finding — say so and quote both sides.

Every figure you cite must carry its population, its basis, and the window it was
measured over. "2,256 429s" without "30 minutes, one host, production journal" is not
a basis.