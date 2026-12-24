# Canonical Model Selection and Stack Re-proposal Protocol

> Canonical protocol for `router-ops`. Use it whenever discovering, admitting,
> comparing, choosing, ordering, pinning, deploying, or rolling back a chat
> model target or combo. `operator-rules.md` remains authoritative for
> operator approval and report shape; the decision log (location in
> `$AR_OPS_OVERLAY`) remains the mandatory record of lane preferences. This
> protocol does not authorize a config, service, benchmark, or lane change by
> itself.

## 1. Authority, scope, and the approved baseline

### 1.1 Order of authority

Use these sources for different facts, and do not blur them together:

1. **The operator's explicit, target-specific ruling** authorizes a change.
2. **This protocol** defines how evidence is gathered and how a proposal is
   made.
3. **`references/operator-rules.md`** defines approval, scoped probing,
   reporting, provider restrictions, lane objectives, and decision-log
   requirements.
4. **The decision log's current-state section** records approved live
   membership, pins, exceptions, and the reasons for them.
5. **The live `config.yaml`** (`$AR_CONFIG_PATH`) shows the configured shape.
   It does not prove that a target is healthy or that a documented semantic
   is true.
6. **The deployed aroute version and live decision headers** establish
   actual routing behavior. Do not infer undocumented behavior from a
   strategy name.
7. **Dated benchmark artifacts** support a proposal. Older prose, lane
   tables, and decision-log entries are history unless their current-state
   entry reaffirms them.

A conflict is a stop-and-reconcile condition, not an invitation to pick the
newest sounding number or silently edit a lane.

### 1.2 The approved baseline is private

Which lanes exist, their exact target/pool shape, and standing exceptions
are deployment-private: read them from the decision log's current-state
section and `$AR_OPS_OVERLAY`, never from this document. Any change to that
baseline requires a new, explicit operator ruling and a fresh evidence
package.

### 1.3 Non-negotiable approval boundary

Discovery and measurement produce a proposal only. Adding, removing,
promoting, demoting, reordering, pinning, or changing the policy of a
target, pool, combo, or lane requires the operator's explicit approval
**before the change**. This includes creating a temporary standalone combo
for benchmarking and deleting one afterward.

Approval must name the exact target and action, or explicitly accept a
specific written proposal containing them. "Keep going", silence, a
successful probe, and a general request to improve a lane are not approval.

## 2. Scoped candidate discovery and the evidence record

### 2.1 Discover only within the requested scope

For each candidate, record:

| Field | Required content |
|---|---|
| Exact target | Full `provider/model` id, including any `:free` suffix |
| Combo id | Separate routable combo id, or `none`; never conflate it with the upstream id |
| Requested role | Lane, target/pool role, standalone alias, or candidate only |
| Provider and credential class | Exact provider, auth method, free/paid/quota class, without secret values |
| Model/version | Upstream model version or alias resolution, with source and retrieval date |
| Context and output limits | Advertised and actually serviceable values, separately labeled |
| Request capabilities | Streaming, tools, reasoning effort, response format, required headers |
| Quality evidence | Dated sources, composite and relevant components, provenance |
| Route evidence | Dated direct-target, standalone-combo, and lane-combo results as applicable |
| Reliability/capacity | Attempted/succeeded counts, errors, load shape, and serving mix |
| Decision state | Candidate, pending, approved, rejected, pinned, or stale, with blocker |

Use `not measured`, `not comparable`, or `unknown` where evidence is absent.
Never fill a gap with a guessed score, context window, price, or latency.

`aroute rankings show --json` / `compare` is the dated Artificial Analysis
source; `aroute rankings refresh` updates it (needs `AR_AA_API_KEY`).

### 2.2 Dated quality evidence and components

Quality evidence must include the source, retrieval date, exact
model/version, reasoning-effort variant where relevant, and whether the
value was independently read or supplied by the operator. Label
operator-supplied values as such.

Record both the composite and the components relevant to the work:

- General reasoning: Artificial Analysis Intelligence Index and
  reasoning/knowledge components.
- Coding and terminal work: terminal-bench and frontier-code style
  components, not just the composite.
- Agentic workflow quality: automation/briefcase-style components.
- Knowledge reliability: the relevant reasoning components.
- Local agentic quality: the dated comparative-ranker run, with coverage
  and reliability validity assessed under §5.

External quality scores describe a model under that benchmark's
conditions. They do not measure our provider route, credential, prompt
translation, or latency. Artificial Analysis TTFT/TPS values are not our
route measurements. A frozen archive or an old table row is historical
evidence until revalidated.

Latency and reliability evidence always carries a measurement date, exact
target, request shape, reasoning effort, timeout, sample count, and upstream
conditions. Re-measure before using latency to order a lane.

## 3. Hard eligibility gates and explicit operator overrides

A candidate must clear every applicable gate before it is eligible for a
proposal. Passing a gate makes it eligible for consideration, not approved
for deployment.

| Gate | Requirement | Failure handling |
|---|---|---|
| **G1. Exact identity and scope** | The full provider/model target is identified and within the operator-approved scope. | Stop. Do not substitute another provider, slug, or alias. |
| **G2. Quality floor and fitness** | Default floor is AA Index **>= 14**, plus fitness on the component matching the lane's work. Unknown quality is `not comparable`, not a pass. | Below-floor or unfit candidates are ineligible unless the operator explicitly overrides the named gate. |
| **G3. Context and output serviceability** | The lane's declared context floor (deployment-private; commonly 256K, with documented exceptions) plus verified serviceable output limit for the intended workload — not merely a combo advertisement. | Below-floor or unverified targets are ineligible unless an explicit, recorded operator exception applies. Never advertise a guessed window. |
| **G4. Provider, auth, and credit eligibility** | The exact target works with the intended credential and account class. Free-tier/promotional providers use only their verified free ids. Distinguish auth failure, paid-model restriction, daily quota, withdrawal, and capacity. | No paid-slug substitution on a free-only credential. No inference from a paid slug's success to a `:free` slug's health. |
| **G5. Request conformance** | The exact target accepts the required streaming, tools, reasoning, headers, endpoint, and output settings. Custom providers declare the correct endpoint for that provider. | Fix only within approved scope or reject the candidate. Do not generalize one provider's URL or headers to another. |
| **G6. Direct-target reliability** | Promotion requires **at least 5 samples on the exact direct target**, with all attempts and failures reported. No unresolved withdrawal, auth failure, non-termination, corruption, or empty-completion pathology. | Fewer than 5 samples is exploratory only. Failures remain in `n/N`; they are not discarded to improve a median. |
| **G7. Agentic fitness** | Large-context and agentic request tests demonstrate usable tool calls, streamed completion, termination, and no relevant repetition/empty-content failure. | A fast HTTP 200 is insufficient. Unresolved pathology blocks promotion unless the operator explicitly accepts a narrowly scoped exception. |
| **G8. Lane-policy fit** | Measured TTFT, reliability, context, and capacity fit the proposed lane's objective and configured policy, including `max_ttft_ms` and `max_attempts` where applicable. | Do not place a target in a lane whose budget or objective it cannot serve. Propose a policy change separately if needed. |
| **G9. Standalone-combo measurement** | When a standalone combo is used as evidence or as a candidate's client-visible route, it must be explicitly approved, contain only the intended exact target, and have dated through-router results with at least **5 samples for promotion**. Record publication, translation, streaming, termination, `served_by`, and `ok/N`. | An unapproved, multi-target, unmeasured, or fewer-than-5-sample standalone run cannot support promotion. Its result does not replace G6 or G10 evidence. |
| **G10. Lane-combo measurement** | Before approving a lane membership, order, target/pool, or policy change, measure the actual or explicitly approved test version of that lane through aroute using representative agentic requests. Record the complete shape, policy, `ok/N`, TTFT/tail latency, errors, attempts, termination, and `served_by` mix. Capacity claims also require §6 load evidence. | A lane result cannot establish an individual member's health or quality. An unexercised target/pool leg remains unverified; a fallback cannot make a failed head look healthy. No lane change proceeds without explicit operator approval. |

No universal numeric reliability percentage or latency threshold is
invented here. The proposal must state the observed `n/N`, latency
distribution, errors, and lane budget so the operator can accept or reject
the residual risk explicitly.

### 3.1 Override record

An operator override is explicit and narrow. Record it in the proposal and,
if a change is approved, in the decision log with:

- exact target, provider, combo, lane, and target/pool role;
- the specific gate being overridden;
- the operator's stated reason and date;
- supporting evidence and remaining risk;
- scope limits and any review/expiry condition.

An override for one gate is not an override for all gates. An override for
one lane does not admit the target elsewhere. An override for one provider
route does not approve another route. Existing documented exceptions remain
exceptions, not evidence that the underlying universal rule disappeared.

## 4. Three different benchmark classes

Never use one class as a substitute for another.

| Class | Path measured | What it can establish | What it cannot establish |
|---|---|---|---|
| **Direct target** | provider endpoint, exact `provider/model` id | upstream health, TTFT/TPS, request conformance | anything about the router's translation, fallbacks, or client-visible behavior |
| **Standalone combo** | through aroute, one target only | the router's own path for that target: publication, translation, streaming, termination | lane behavior, fallback mix, or comparative quality |
| **Lane combo** | through aroute, the real target/pool shape | end-to-end lane behavior: `ok/N`, `served_by` mix, failover, tail latency under the real policy | an individual member's isolated health or quality |

A candidate's evidence class must match the claim being made. A direct
target cannot prove a lane; a lane cannot prove a member; a standalone
combo cannot prove either.

## 5. Comparative ranker method and validity

When a comparative (LLM-judged) ranking is part of the evidence:

- **Common method and controls:** identical prompt set, identical request
  shape, identical effort settings across every candidate; the judge sees
  outputs in randomized order; record permutations.
- **Coverage and reliability validity:** report how many prompts each
  candidate actually answered (`ok/N`), and score failures as failures —
  never silently drop them from the aggregate. A ranking over uneven
  coverage is a reliability report wearing a quality costume; say which it
  is.
- **Preflight:** before a full run, exercise every candidate on a small
  fixed set and record which legs are coverage-qualified. Legs that cannot
  serve the request shape are excluded *by name*, not averaged in.

## 6. Reliability and capacity evidence

### 6.1 Reliability

`ok/N` with N ≥ 5 for promotion evidence (§3 G6/G9/G10), all failures
retained, error classes recorded (`throttled`, `quota_exhausted`,
`upstream_error`, timeouts — see `error-taxonomy.md`).

### 6.2 Capacity

Before claiming a lane can carry load, run a recorded load shape (concurrency,
duration, request mix) and capture the `served_by` distribution, cooldown
behavior, and tail latency. A single-stream probe is not capacity evidence.

## 7. Choosing membership, order, pins, and pool roles

### 7.1 Membership before ordering

Decide *who belongs* (gates + lane objective) before *what order*. Ordering
a lane whose membership is wrong produces a confident wrong answer.

### 7.2 `targets:` vs `pool:` and strategy semantics

Read the deployed aroute source for what the configured strategy actually
does (`p2c`, `priority`, ...). Do not infer semantics from the strategy
name; the docs and the code are the contract.

### 7.3 Operator pins and scope restrictions

An operator pin ("only in lane X", "never in lane Y") is a membership rule
with the force of §0c. Record it in the decision log when granted.

### 7.4 Proposal and approval package

Every proposal contains: the exact target(s), the evidence tables from §2.1,
the gates cleared and any overrides sought, the lane(s) affected with
before/after order, the rollback path, and the decision-log entry drafted.
Then wait.

## 8. Approved deployment runbook

A config deploy restarts a service; a code deploy replaces the executable.
The two halves fail differently — a stale local binary is obvious, a stale
remote binary serves the bug to every remote client silently.

### 8.1 Preflight and backups

- `git status` — know what is dirty; foreign work stays out of the commit.
- `aroute --version` on every host vs the source `Cargo.toml` version; the
  source must be >= deployed.
- Timestamped backups of `config.yaml` and any guard canonicals before any
  write.

### 8.2 Edit and mirror safely

Edit `$AR_CONFIG_PATH` with the `aroute` verbs where they exist (each owns
its section); hand-edit only what no verb owns. If the deployment mirrors
config across hosts, the host-specific exceptions are whatever the overlay
declares — never copy secret-bearing files wholesale.

### 8.3 Validate, restart, and synchronize

`aroute doctor` must pass before restart; restart the service; re-run
`aroute harness check` and apply harness state so removed ids disappear.

### 8.4 Live verification

Probe the actual bug/lane through the real client path on **each host**:
`curl "$AR_BASE_URL/chat/completions"` with the gate token, both dialects if
the change touched translation, asserting the full expected output arrives —
leading-token loss shows up exactly there. `active` + port listening is
necessary, not sufficient.

### 8.5 Re-arm guards only from the verified approved state

Guard/drift canonicals re-arm only after live verification passes, from the
verified state — never from the intended state.

## 9. Mandatory decision-log updates

See `operator-rules.md` §0e. The decision log is updated in the same session
as the change, with the operator's stated reasons and the negative space.

## 10. Ongoing measurement and rollback

### 10.1 Ongoing measurement

Keep dated direct-target, comparative, lane-combo, and capacity evidence
current for the workload each lane actually serves. Re-measure after
provider/model/effort changes, upstream incidents, lane changes, harness
translation changes, or reports of stalls.

Track at minimum: quality and relevant components with source dates;
direct exact-target `ok/N`, TTFT/TPS distributions, and error classes;
comparative coverage and validity limitations; lane `served_by` mix,
failover rate, p50/p95 TTFT, and stream termination; capacity and cooldown
state; config, guard, drift, and harness-sync state.

A historical ranking remains useful history but cannot justify a new
reorder without fresh route evidence and a validity review.

### 10.2 Rollback

The deployment approval should name rollback triggers and authorize
restoration of the identified last-known-good artifact. Triggers include
failed validation, unexplained config drift, wrong or unintended
`served_by`, broken streaming/tool behavior, material reliability
regression, service failure, or harness inconsistency.

On a trigger:

1. Stop further deployment and preserve logs/evidence without exposing
   secrets.
2. Under the approval's rollback authority, restore the exact prior config
   and prior guard/drift canonicals on every host using the guarded restore
   procedure.
3. Restart the routers, reapply local harness state so removed ids
   disappear, and repeat live verification per host.
4. Prove doctor, drift, and harness checks clean.
5. Update current state and append the rollback reason, evidence, and
   verification to the decision log. Do not silently delete the failed
   proposal's history.

If no rollback authority was granted, report the failure and proposed
restoration immediately and wait for explicit operator direction rather
than inventing a new lane state.
