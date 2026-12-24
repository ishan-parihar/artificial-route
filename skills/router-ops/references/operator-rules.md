# Router Ops rules — approval, scope, and report shape

> Read this before adding, removing, reordering, or reporting on anything.
> These rules exist because specific mistakes were made and corrected. They
> are not stylistic preferences. Deployment-specific detail (which lanes
> exist, which providers are free-tier-only, where the decision log lives)
> comes from `$AR_OPS_OVERLAY` — the rules themselves are universal.

## 0. NO MODEL ENTERS A LANE WITHOUT EXPLICIT APPROVAL

Adding, promoting, demoting, or reordering a model in any lane requires the
operator's explicit approval first. Being fast, being free, or answering
HTTP 200 is **not** approval. Measure and *propose*; do not apply.

**Why:** a model was once put into two lanes on the strength of a 0.33 s
probe. Nobody had asked for it. It was removed on request. A probe result is
an input to a decision the operator makes; it is not the decision.

**What to do instead:** measure, report as a proposal (target, measured
TTFT/TPS, which lanes it could serve, what it would displace), wait, then
apply.

**What counts as approval:** the operator naming the target, or the operator
yes-ing a specific proposal for a specific target. "Keep going" on general
work, silence, or "the lane is slow" is not approval for a new model.

---

## 0a. A NAMED TARGET IS A SCOPE, NOT A SUGGESTION

When the operator writes `provider/model`, the provider part is binding.
Probe that one target. Do not then also probe every other route to the same
model.

**Why:** an operator asked to "test `nvidia/some-model`" and received a
four-provider sweep, three of which were never asked about. It buried the
one answer they wanted.

Cross-provider comparison is a separate request. Ask before doing it. If the
single named target fails, report the failure and stop; do not go looking
for a working route to "save" the request unless asked.

---

## 0b. EVERY REPORT IS A COMPLETE MULTI-TABLE REPORT

Whenever this skill is invoked and lane, model, or provider state is being
reported, the reply contains all of these tables. Not one of them, and never
a prose summary in place of one. **A missing table is a failed response.**

| # | Table | Contents |
|---|---|---|
| 1 | **Stack lanes, current order** | One row per stack combo, members **in configured order**, each with provider, measured TTFT/TPS **and** its Artificial Analysis numbers (`aroute rankings`). |
| 2 | **Every target in those stacks** | One row per distinct target across table 1, with AA Index and the component matching the lane's job. |
| 3 | **Non-stack combos** | Every other live combo (decision lanes, single-target combos), with TTFT/TPS where measurable and the failure reason where not. |
| 4 | **Potential single models NOT in a combo** | Candidates only, filtered by the deployment's quality floor (default AA ≥ 14 unless the overlay says otherwise). One row each: measured TTFT/TPS, AA Index and components, which lanes it could serve, and why it is not already there. |

**Rules for the tables:**

- **Never invent a number.** No AA page means `not comparable`, never a guess.
- **Latency expires.** Date every measurement; re-measure before reordering
  a lane on it.
- **Unmeasured lanes are marked unmeasured**, not omitted and not filled in.
- Table 4 is quality-filtered. "Almost every model on every provider" is not
  a candidate list.
- A lane's **row total** (measured end to end) is separate from its per-target
  rows, and both belong in table 1.

---

## 0c. LANE ORDER IS BY OBJECTIVE, NOT BY HABIT

Each stack lane has a declared objective (recorded in the overlay / decision
log), and member order must follow it:

| Objective | Order by |
|---|---|
| Quality first | AA Index descending, ties broken on the component that matches the work |
| Speed first | measured TTFT ascending among models that clear the quality floor |

A lane that is meant to be quality-first must not open with a fast-but-weaker
model just because it is fast, and a speed-first lane must not open with a
very slow median target. Report the objective next to the lane so the
ordering is auditable.

The quality floor still applies to every lane, including speed-first ones.
Speed picks the order among acceptable models; it does not admit a
sub-floor model to the stack.

### A lane's objective is also a **membership** rule, not only an order rule

An objective excludes as well as orders. A model that is fast but not a
quality-reasoning model does not belong in a quality lane at any position —
not as a fallback, not as a tail entry. "It could serve if nothing else
does" is the argument that puts a speed model in a quality lane, and it is
the wrong one: a quality lane's fallbacks are still quality lanes, and the
router will use them.

The floor is the *entry* bar. A lane's objective is the bar for *membership*,
and it is higher. Read the objective before adding a target to a lane, not
only before ordering it.

---

## 0d. FREE-TIER-ONLY PROVIDERS TAKE FREE IDS ONLY

Some credentials are free-tier or promotional accounts (the overlay names
which). On those, use **free model ids only** — ids ending `:free` or the
provider's free alias. Paid slugs on these credentials do not work in
production.

**Why:** slots on a zero-credit account will answer a paid request during a
manual probe — and still fail in production, because free promotional models
are served from a different bucket than paid ones. A probe of a **paid**
slug tells you nothing about whether the **free** slug works.

**Always probe the exact `:free` id the lane will use, with several samples,
before believing a route works.**

Consequences:

- When a free-tier cap is hit, the error body says so
  (`*_LIMIT_REACHED`-class codes, `x-should-retry: false`). That is a daily
  quota and it clears on its own; it is not a dead provider.
- A 401 on these providers is **not** a dead key by itself. `INVALID_TOKEN`
  means replace the key; paid-model or promotion-limit rejections mean the
  key is valid.
- Keep **one** provider entry per shared upstream account. A duplicate looks
  like a second route and takes the fallback chain down with the first one
  when the shared account is out of credits.

---

## 0e. EVERY LANE OR COMBO CHANGE UPDATES THE DECISION LOG

Any change to `combos:` — adding, removing, reordering, renaming, or
changing a lane's `max_ttft_ms`/`max_attempts` — is **not finished** until
the decision log is updated in the same session: the current-state section
reflects the new live config, and a dated entry is appended recording
**what changed and why, in the operator's own stated reasons** (e.g. "AA
score too low", "unreliable", "no creds"), not just the mechanics.

The decision log's location is deployment-private — check
`$AR_OPS_OVERLAY`. Its job is how this skill "learns" the operator's taste:
an agent that reads it before proposing will not re-suggest a model the
operator already rejected, and will know *why* exceptions exist.

**What counts as a reason worth recording:** the operator's words, an AA
score ruling, a measured failure mode (quota class, withdrawn slug,
capacity gate), a decorrelation intent, or an explicit scope limit ("only
in the speed lane", "never in the quality lane"). "Config was edited" is not
a reason.

**Also record negative space:** when the operator declines a proposal or a
model stays pending, log the pending state and its blocker so the next
session knows it was offered and not forgotten.
