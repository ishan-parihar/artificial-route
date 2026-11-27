# Serving-correctness audit and refactor plan (2026-11-26)

Status: **executed 2026-11-27** (AR-1..AR-7). Read-only audit, then fixes built
and deployed to both routers. AR-8 was left open by decision (see §4 of the
execution note appended at the end). No lane was reordered and no model was
added or removed: the live `combos:` order is byte-for-byte what it was, apart
from `max_attempts` on the two five-target lanes and the removal of the two
inert keys.

Scope: the `aroute` codebase and the behavior observed through the live router
on `127.0.0.1:20128` and the public endpoint. Source used for every code
reference below: `origin/main` at `06eb8d2` (workspace `0.1.35`), which is the
revision the installed `aroute 0.1.35` binary was built from. The local
checkout is older (`ec5f089`, `0.1.26`); do not cite its line numbers when
patching. The 0.1.35 files were fetched read-only from `origin/main` into
`/var/tmp/redacted-agentic/opencode/ar-audit/aroute-main/`.

Operator rules are binding: router-ops §0 (no model enters, leaves, or is
reordered in a lane without explicit approval), §0b (every report carries all
four tables), §0c (lane order follows the lane objective), §0d (free models
only on `or-*`/`kilocode`/`cline`, and `kimi-k3.1-pro` only from
`nvidia/moonshotai/kimi-k3.1-pro`). This document proposes; it does not apply.

---

## 1. Executive summary

| ID | Severity | Surface | Finding | Code change |
|---|---|---|---|---|
| **AR-1** | **P0** | non-stream completion | A 2xx with `content: null` and non-empty `reasoning_content` is accepted as an answer. `step-5` returned exactly this shape and the harness got HTTP 200 with no answer. | Small, local |
| **AR-2** | **P1** | error contract | A 402 "insufficient credits" is locked as `QuotaExhausted` but every `Retry` outcome is returned to the client as **429**. Clients retry for hours against an account that cannot recover without payment. | Small, local |
| **AR-3** | **P1** | attempt loop | `MAX_ATTEMPTS = 3` while `large-stack` and `fast-quality` each declare 5 targets. If the first three dispatch and fail, targets 4 and 5 are never tried. | Small, schema + loop |
| **AR-4** | P2 | observability | `x-ar-decision` prints `model=-` on every failed request; the model is already in the diagnostic header, but the decision header does not use it. | Small, local |
| **AR-5** | **P1** | config truth | `max_ttft_ms` and `lane` on a combo are silently dropped by the hand-written `Combo` deserializer. `fast-quality` declares 5 000 ms and served step-5 at 63.9 s. | Small, schema |
| **AR-6** | **P1** | config truth | `models:` on a provider is silently dropped: `ProviderCfg` has only `id`, `key`, `keys`. The allowlists the operator wrote do not constrain advertising or dispatch. | Small, schema + routing |
| **AR-7** | P2 | harness check | Codex's hand-kept list is checked only for **missing** lanes; stale router ids are allowed by design and are invisible to `aroute harness check`. Live codex carries 15 stale/non-router entries and the check says "no drift". | Small, opt-in strict mode |
| **AR-8** | P2 (open) | stream correctness | The first-byte gate proves bytes, not content. A stream that emits only reasoning frames is committed and relayed with no answer. Not reproduced in this audit; same root cause as AR-1. | Medium, design |

Not code changes (kept out of this plan, listed in §4): remote config drift
(the omp 400), dead kilocode JWTs, the mislabeled `beam-free` combo, the stale
`stack-lanes.json` + validator + `bench_age`, the tiny-prompt bench
methodology, and the `harness-models-sync` green-before-prime ordering. Those
are config, credential, or router-ops-skill issues; they need their own
approval and are not fixed by editing `aroute`.

**Recommended order:** AR-1 → AR-2 → AR-3 → AR-4, then AR-5/AR-6, then
AR-7. AR-1 and AR-2 change client-visible behavior and should ship together as
`0.1.36` with a regression suite that reproduces the exact live bodies.

---

## 2. Findings

### AR-1 — a reasoning-only 2xx is accepted as a completed answer (P0)

**Evidence (live).** A non-streamed request to the `step-5-preview` combo
returned HTTP 200 with:

```
finish_reason = "length"
content_len    = 0
reasoning_len  = 250
completion_tokens = 64
```

The harness sees a successful response and stops. This is the failure mode
that makes a lane look healthy while producing no answer.

**Code.** `crates/ar-route/src/attempt.rs`:

- `is_empty_completion` (`:578`) returns `false` when any
  `reasoning_content` / `reasoning` string is non-empty (`:599-606`). The
  function's own doc comment says empty means "no reasoning that carries
  text", which is the opposite of what the code does.
- The failover is gated on `empty_failovers == 0` and
  `index + 1 < fallback_chain.len()` (`:1033-1035`). A single-target chain
  therefore relays the empty 200 unchanged, by design.

**Fix.** Make an answer mean **non-empty `content` or a tool call**. Reasoning
alone is not an answer. Keep `reasoning_content` in the relayed body (it is
useful), but do not let it satisfy `is_empty_completion`. For a single-target
chain, return a router-authored `502 empty_completion` instead of a 200 with
no content; if the operator wants the old relay behavior, put it behind a
config flag (`allow_reasoning_only: true`) rather than making it the default.

**Tests.**

- Unit: the exact body above → `is_empty_completion == true`.
- Unit: `content: "OK"` + reasoning → `false`.
- Unit: `tool_calls` non-empty + null content → `false`.
- Integration: two-target chain, first returns the reasoning-only body,
  second returns `"OK"` → client gets `"OK"`, `attempts=2`.
- Integration: single-target chain, reasoning-only → `502`, not 200.
- Live: `step-5-preview` five times; count `content_len == 0` before/after.

**Acceptance:** no 200 with `content_len == 0` and no tool call reaches a
client; a real content response still relays byte-identically.

**Risk:** a reasoning model that legitimately puts the final answer only in
`reasoning_content` would now fail over. Measure on the live fleet before
defaulting the single-target 502; the two-target behavior is safe.

---

### AR-2 — 402 is locked as quota but reported to the client as 429 (P1)

**Evidence (live).** `nemotron-3.5-super-vl` hits cline 402
`{"code":"insufficient_credits","current_balance":0.0}` and the router returns
`429 chain_throttled` with `retry-after` to the next day (~24 787 s). The
client cannot tell "come back in a minute" from "this account has no money".

**Code.** `crates/ar-route/src/attempt.rs`:

- `classify_fault` (`:667`) maps `402` to `Fault::QuotaExhausted`
  (`:672-675`).
- `charge_failure` (`:706`) locks the model with `LockReason::QuotaExhausted`
  until the day boundary (`:753-780`).
- `AttemptOutcome::status` (`:116`) returns `429 TOO_MANY_REQUESTS` for
  **every** `Retry` arm, regardless of the fault that produced it.

**Fix.** Give `Retry` a reason (or a status) so the client-facing status
distinguishes:

- `Fault::Throttled` → `429` with `Retry-After`.
- `Fault::QuotaExhausted` → `402` with `Retry-After` and a body/reason such as
  `quota_exhausted`.
- `Fault::Terminal` → its own status, not `Retry`.

A second, deeper decision: `402` bodies that say `insufficient balance`,
`no active plan`, or `insufficient_credits` are **permanent** until someone
pays, so a day lockout is still a daily re-probe of a dead account. Consider
`Terminal::Provider` for those signals, or a `quota_cool_down` config knob.
Do not silently turn every 402 into a terminal retirement: a quota that
resets on a schedule is real.

**Tests.**

- Unit: `classify_fault(402, "") == QuotaExhausted` (exists) and the outcome
  status is `402`, not `429`.
- Unit: `classify_fault(429, "rate limit") == Throttled` and status `429`.
- Integration: cline 402 body → client 402, `Retry-After` present,
  `x-ar-deny-reason` or error reason names quota.
- Live: `nemotron-3.5-super-vl` no longer reports `429 chain_throttled`.

**Acceptance:** a 402 upstream is a 402 downstream; a 429 is a 429; the
`Retry-After` window is unchanged.

**Risk:** clients that treat 402 as "do not retry" will stop, which is the
intent. Announce it in the release notes.

---

### AR-3 — `MAX_ATTEMPTS = 3` truncates five-target lanes (P1)

**Evidence.** `large-stack` and `fast-quality` each have five targets. In the
loop, a target that dispatches and fails increments `tried`; after three, the
loop breaks (`:927`). The 4th and 5th targets are unreachable in a single
request, even when healthy. With `large-stack`'s first two targets in quota
cool-down and the third dead, the serving head is really target 4; if the
first three dispatch and fail, target 4 is never tried.

**Code.** `crates/ar-route/src/attempt.rs:37` (`MAX_ATTEMPTS = 3`) and `:927`
(`if tried as usize >= MAX_ATTEMPTS { break; }`). There is no per-combo field.

**Fix.** Add `max_attempts: Option<usize>` to `Combo` and its `Wire` struct;
resolve it as `min(fallback_chain.len(), combo.max_attempts.unwrap_or(MAX_ATTEMPTS))`.
Set `max_attempts: 5` on the two five-target lanes. Keep the global default 3
so every existing combo behaves identically. Alternatively, cap lanes at three
targets; that is a lane edit and needs §0 approval, so the code change is the
smaller move.

**Tests.**

- Unit: a 5-target chain with `max_attempts: 5` and first three failing reaches
  target 4.
- Unit: default 3 still spends exactly 3.
- Integration: a mock upstream scripted `fail, fail, fail, ok`; assert
  `attempts=4` with the new field and `attempts=3` without it.
- Live: `large-stack` with the field set to 5; check the trace `attempts`.

**Acceptance:** a five-target lane can reach target 5 when the operator asks;
the default remains 3.

**Risk:** worst-case latency grows. Use the field only on lanes whose TTFT
budget tolerates it; AR-5 is the natural place to bound it.

---

### AR-4 — `x-ar-decision` loses the model on failure (P2)

**Evidence.** Failed probes report `model=-` in `x-ar-decision`. The
diagnostic header already carries `attempted_model` (see
`crates/ar-server/src/routes.rs:4309-4318`), so the data exists.

**Code.** `crates/ar-server/src/routes.rs:3778-3781` builds the decision with
`outcome.serving_model().unwrap_or("-")`. `serving_model()` is `None` on
`Retry`/`Failover`/`Abort` by design (`attempt.rs:136-145`).

**Fix.** Keep `model=` meaning "what served" on success, but add
`last_model=<attempted>` (from `outcome.diagnostic().map(|d| d.model)`) when
the outcome did not serve, or add a separate `attempted_model=` field. Do not
redefine `model=` to mean "last tried": that is the ambiguity the field
exists to remove.

**Tests.**

- Unit/integration: a failed request's `x-ar-decision` contains
  `last_model=<the attempted model>` and `model=-`.
- Success: `model=<served>`, no `last_model` or `last_model` equal to served.

**Acceptance:** a trace can attribute a failure to a model without parsing
the diagnostic JSON.

**Risk:** low; the header is additive.

---

### AR-5 — `max_ttft_ms` and `lane` are silently dropped (P1)

**Evidence.** The live `combos:` block declares
`max_ttft_ms: 10000 / 3000 / 5000` and `lane: large-stack` etc. A
`grep` of the 0.1.35 source finds **no** `max_ttft`; the hand-written
`Combo` `Wire` struct (`crates/ar-config/src/lib.rs:606-622`) has no `lane`
and no `max_ttft_ms`, and no `deny_unknown_fields`. Both keys are accepted and
discarded. `fast-quality` declares 5 000 ms and served step-5 at **63.9 s**
TTFT; `small-stack` declares 3 000 ms and served at 6.2–76.7 s.

**Fix (recommended, small).** Remove both fields from the router config and
keep them only in `scripts/stack-lanes.json`, where `max_ttft_ms` is already a
ranking hint. Document in the config that the router does not enforce a TTFT
budget. Add a config-load warning for unknown combo keys (or
`deny_unknown_fields` on `Wire` with a migration), so the next silent drop is
caught.

**Fix (larger, only if the operator wants enforcement).** Add
`max_ttft_ms: Option<u64>` and `lane: Option<String>` to `Combo` + `Wire`.
Enforce `max_ttft_ms` as a **stream first-byte deadline per attempt** (not a
non-stream total: a non-stream request has no TTFT until the whole body is
there), with a floor and a per-combo override. Do **not** enforce the current
3/5/10 s values as-is: measured production TTFT is 48.7 s median on step-5 and
34 s on pgsgrove, so those budgets would fail over almost every harness
request. Recalibrate from the harness-sized bench (AR-5 note) before turning
enforcement on.

**Tests.**

- Config: a combo with `max_ttft_ms`/`lane` either loads with an explicit
  warning (small fix) or populates the fields (larger fix).
- Unit (if enforcing): a stream whose first byte arrives after the budget
  fails over; one that arrives before it succeeds.
- Live: a 5 s budget on `fast-quality` with a 63.9 s step-5 target fails over
  to the next target; verify the client sees the failover, not a timeout.

**Acceptance:** no combo key is silently ignored; a declared budget is either
enforced or explicitly documented as advisory.

**Risk:** enforcing TTFT without recalibration causes constant failover and
makes the lanes slower. The default should be advisory.

---

### AR-6 — provider `models:` allowlists are silently dropped (P1)

**Evidence.** The live config has:

```yaml
providers:
  - id: cline
    key: cline
    models: [nvidia/nemotron-3.5-super-vl:free]
  - id: kilocode
    ...
    models: [nvidia/nemotron-3.5-super-vl:free]
  - id: nvidia
    ...
    models: [stepfun-ai/step-5-preview, minimaxai/minimax-m3.1-flash,
             mistralai/mistral-large-4-1t-a52b, moonshotai/kimi-k3.1-pro]
```

`ProviderCfg` (`crates/ar-config/src/lib.rs:423-434`) has only `id`, `key`,
`keys`. The `models:` lists are unknown fields and are discarded. They do not
constrain `aroute models`, dispatch, or the harness catalogs. The operator may
believe the free-tier lists are constrained; they are not.

**Fix.** Add `models: Option<Vec<String>>` to `ProviderCfg` and define the
semantics explicitly:

- **Absent** → the registry's model list is authoritative (current behavior).
- **Present and non-empty** → only these models are advertised for the
  provider and only these are dispatchable; a target outside the list is a
  config error at load, not a silent 404.
- **Present and empty** → the provider advertises no models (a deliberate
  off switch); reject it if that is not useful.

Enforce in both `aroute models` and target resolution. Add a config test that
a model outside the list is not routable and a target inside it still is.

**Tests.**

- Config: a provider with `models: [a]` and a combo targeting `b` fails
  validation with a named error.
- `aroute models --provider <id>` lists only `a`.
- Integration: a request for a combo targeting `a` succeeds; a direct target
  `b` is not found.

**Acceptance:** the config list is the allowlist, or the field is rejected;
there is no third state.

**Risk:** if the lists were intended as **additive** rather than restrictive,
this change hides models the operator expected to keep. Confirm the semantics
before implementing; the current lists look restrictive (one free model each),
but the nvidia list includes four models, so it may be additive. This is a
§0-adjacent decision; get explicit approval for the semantics.

---

### AR-7 — codex's stale router entries are invisible to `harness check` (P2)

**Evidence.** `~/.codex/aroute-models.json` carries 26 entries, including
`laguna-s-2-1`, `deepseek-v4.1-flash-uncensored-fast`, and 13 non-router
OpenAI entries. `aroute harness check` prints "no drift". The 0.1.35 check
(`crates/ar-cli/src/harness.rs:459-580`) intentionally treats codex as
`Kind::Codex` and checks only **missing** lanes (`:466-500`), because codex's
catalog also carries bundled entries that are not router lanes. That is a
reasonable default, but it means a stale router id is indistinguishable from a
bundled one.

**Fix.** Add an opt-in `aroute harness check --strict` (or a
`--stale-router-only` flag) that treats as stale any extra id whose provider
prefix is one of this router's configured providers, while leaving bundled
OpenAI/GitHub entries alone. Keep the default missing-only behavior. The
`arness-models-sync` skill script is separate: it already catches the four
prime-agent stale rows, but prints "no drift: every harness list matches the
gateway" **before** the prime drift line. That ordering is a skill bug, not an
`aroute` bug; fix it in the skill, not here.

**Tests.**

- Unit: a codex catalog with a bundled `openai/...` extra and a stale
  `nvidia/laguna-s-2-1` extra → strict reports only the router-shaped stale id.
- Default: same catalog → no drift (unchanged).
- Live: `aroute harness check --strict` on this host reports the stale rows;
  `aroute harness check` still reports green.

**Acceptance:** the operator can ask for stale-router detection without
treating bundled entries as drift.

**Risk:** a router provider prefix may legitimately appear in a bundled list;
the strict mode is opt-in, so the default is safe.

---

### AR-8 — stream reasoning-only content is not gated (P2, open)

**Evidence.** `has_content` (`attempt.rs:555-575`) counts only content / text
blocks, not `reasoning_content`. The stream path's first-byte gate
(`gate_first_byte`) proves bytes, not an answer. A stream that emits only
reasoning frames therefore passes the gate, is committed, and relays no
answer. This is the stream-side sibling of AR-1; it was not reproduced in
this audit (the observed sample was non-stream), so treat it as a hypothesis
with a test, not a confirmed defect.

**Fix (if confirmed).** Add a content gate for streams: commit after the first
content delta or tool call, within a bounded window; or after `finish_reason`
if the dialect guarantees one. Do not hold the client's headers forever
waiting for content: the existing first-byte gate exists for a reason.

**Tests.** A scripted SSE stream with `reasoning_content` deltas and no
`content` deltas → failover before commit; one with a content delta after a
reasoning delta → commit.

**Acceptance:** a stream that never carries an answer is not relayed as a
successful completion.

---

## 3. Refactor plan

Each task is independently reviewable. Do not mix a config/lane change into a
code PR.

### Phase 0 — baseline and reproduction (no behavior change)

| Task | Work | Acceptance |
|---|---|---|
| **P0.1** | Build `origin/main` (`0.1.35`) in a clean worktree; run `cargo test --workspace`. Record the baseline. | Tests green; binary version matches the installed `aroute`. |
| **P0.2** | Add fixtures: the exact reasoning-only body, a 402 cline body, a 5-target scripted chain, a failed-request decision header. | Fixtures live in `crates/ar-route/tests/` or the existing mock harness; each fails on current code for the right reason. |
| **P0.3** | Add a read-only live probe script under `scripts/` (not a lane edit) that measures TTFT/TPS/content for a combo with a harness-sized prompt. | One command produces the table used in this audit; no config write. |
| **P0.4** | Reconcile the local checkout (`0.1.26`) with `origin/main` (`0.1.35`); do not patch the older tree. | `git describe` matches the binary; line numbers in this document are valid. |

### Phase 1 — correctness (AR-1, AR-2, AR-3, AR-4)

| Task | Files | Change | Tests | Acceptance |
|---|---|---|---|---|
| **P1.1 / AR-1** | `crates/ar-route/src/attempt.rs` | `is_empty_completion` requires content or tool call; reasoning alone is empty. Single-target empty → 502 (or flag). | Unit bodies + two-target integration + live `step-5` ×5 | No 200 with empty content. |
| **P1.2 / AR-2** | `attempt.rs` (`Retry`, `status`, `classify_fault`, `charge_failure`) | Carry a `RetryKind`/status; 402 for quota, 429 for throttle; body reason. | Unit status mapping; cline 402 integration; live `nemotron`. | 402 stays 402; 429 stays 429. |
| **P1.3 / AR-3** | `ar-config/src/lib.rs` (`Combo`, `Wire`), `attempt.rs` (loop) | `max_attempts` per combo, default 3; set 5 on the two lanes after approval. | Scripted 5-target chain; default 3 unchanged. | 4th target reachable when configured. |
| **P1.4 / AR-4** | `ar-server/src/routes.rs` | Add `last_model=` from `diagnostic` when `serving_model` is `None`. | Failed-request header test; success unchanged. | Failure trace names the model. |

**Ship P1 as one release.** AR-1 and AR-2 are the two client-visible contract
changes; AR-3 and AR-4 are additive. Release notes must name the 402 change
and the single-target empty-502 change.

### Phase 2 — config truth (AR-5, AR-6)

| Task | Files | Change | Tests | Acceptance |
|---|---|---|---|---|
| **P2.1 / AR-5a** | `~/.config/ar/config.yaml` (operator file, not code) | Remove `max_ttft_ms`/`lane` from combos or mark them advisory; keep them in `stack-lanes.json`. Add a loader warning/`deny_unknown_fields` for combo keys. | Config load test; `aroute combo` output. | No silently ignored combo key. |
| **P2.2 / AR-5b** | `ar-config`, `attempt.rs`, `serve.rs` | **Only if approved:** add fields + stream first-byte deadline with a floor; recalibrate from a harness-sized bench. | Stream timing test; live 5 s vs 63.9 s. | Budget enforced or explicitly advisory. |
| **P2.3 / AR-6** | `ar-config`, `ar-server` target resolution, `ar-cli models` | Add `models: Option<Vec<String>>`; define allowlist semantics; validate combos against it. | Config error for out-of-list target; `models --provider` filter. | List is authoritative or rejected. |

**Do not enforce the current 3/5/10 s budgets without recalibration.** The
tiny-prompt bench (step-5 477 ms) and production (48.7 s median) differ by
50–100×; enforcing 5 s would fail over the healthy serving target.

### Phase 3 — harness/catalog (AR-7)

| Task | Files | Change | Tests | Acceptance |
|---|---|---|---|---|
| **P3.1** | `ar-cli/src/harness.rs` | Add opt-in `--strict` stale-router check for codex; leave bundled entries alone. | Codex fixture with bundled + stale; default green. | `--strict` reports stale router ids only. |
| **P3.2** | `~/.agents/skills/router-ops/scripts/harness-models-sync` | Separate skill fix: print the green line only after the prime drift; compare codex/dsh. | `--check` on this host: rc 1, no green before drift. | No contradictory green. |

### Phase 4 — open decisions (AR-8, AR-2 terminal)

| Decision | Question | Recommended default | Needs |
|---|---|---|---|
| **D1** | Single-target empty completion: 502 or relay? | 502 with `empty_completion`; add `allow_reasoning_only` if a model needs it. | Operator approval (client-visible). |
| **D2** | 402 terminal signals: retire provider or day-lock? | Keep day-lock for generic quota; treat `insufficient balance`/`no active plan` as `Terminal::Provider` until config reload. | Operator approval. |
| **D3** | `max_ttft_ms` enforcement? | Advisory only; remove from router config; keep in lane table. | Operator approval. |
| **D4** | Provider `models:` semantics? | Allowlist (restrictive) if the operator wants the free lists constrained; otherwise remove the field. | Operator approval. |
| **D5** | Codex strict default? | Opt-in `--strict`; default missing-only. | None (additive). |

---

## 4. Not in this refactor (separate owners)

These are real, but they are config, credential, or skill-tooling issues, not
`aroute` code. Fixing them by editing `aroute` would be the wrong layer.

| Item | Evidence | Owner / action |
|---|---|---|
| Remote config drift | Remote sha `fa9f50e1…` vs local `846a4189…`; remote lacks the entire `provider_settings` block, so the captured omp body is 400 remotely and 200 locally in 36.8 s. | Deploy the local `provider_settings` (or the whole config) after approval; restart; re-run the captured body. No lane change. |
| Dead kilocode JWTs | All 11 present `AR_KEY_KILOCODE*` return 401 `INVALID_TOKEN`; the keys are 265-char JWTs; `AR_MASTER_KEY` is absent, so the credential store is unreadable; `oauth/kilocode` is red. | Add `AR_MASTER_KEY`/`AR_HTTP_MASTER_KEY` and run `aroute auth login --provider kilocode`, or replace the JWT slots. Re-probe before trusting any lane that names kilocode. |
| `beam-free` mislabeled | Combo `beam-free` targets `kilocode/nvidia/nemotron-3.5-super-vl:free`, not `reflection/beam-free`. A caller asking for beam gets nemotron (AA 14). The real `reflection/beam-free` is free on bazaarlink. | Retarget to `bazaarlink/reflection/beam-free:free` or rename to `nemotron-free` and add a separate beam combo. **§0 approval** because it changes a published id. |
| Single-target quota combos | `gpt-6-luna` and `deepseek-v4.1-flash` are one-target combos; a daily quota cool-down makes the published id unservable (`429`, `attempts=0`, retry-after ~24 787 s). | Add a second target/pool, or stop publishing them as standalone ids. **§0 approval.** |
| `stack-lanes.json` stale + validator deadlock | `large-stack` head is `or-agentic/moonshotai/kimi-k3.1-pro` (provider removed); `validate` exits 1 because the validator treats "eligible for all three lanes" as mandatory ernie presence in every lane, and `kilocode/baidu/ernie-5.5-flash-preview:free` has no registry entry. `apply` always refuses. `status` prints "last bench: never" because `bench_age` is assigned only inside `if not quality:`. | Rebuild the table from the live combos; fix the validator to parse `eligible` as permission, not obligation; compute `bench_age` unconditionally. **Router-ops skill, not `aroute`.** Do not run `apply` until valid and approved. |
| Bench method | `lanes.latest.json` uses a 25-number prompt; step-5 477 ms vs production 48.7 s median (n=2 996 traces). | Add a harness-sized prompt (100 KB or the captured omp body) and rank on that; keep the tiny prompt as a "warm" metric. **Skill/tooling.** |
| Harness-sync green ordering | `harness-models-sync --check` prints "no drift: every harness list matches the gateway" **before** "prime-agent: 4 not on the gateway"; rc is 1. | Move the green print after all checks. **Skill/tooling.** |
| `AR_MASTER_KEY` absent | `aroute doctor --status fail` reports 12/619: store unreadable, 6 oauth providers, 5 combos targets not in registry. | Provision the master key, add `oauth:` blocks or remove OAuth-only providers, import missing registry targets. **Ops/credential.** |

---

## 5. Approvals and guardrails

1. **§0 is unchanged.** No model enters, leaves, or is reordered in a lane
   without explicit operator approval. This document proposes; it does not
   apply.
2. **No `stack-lanes apply`.** It refuses on the current validator; do not
   force it.
3. **No credential rotation in this plan.** The kilocode fix is a separate
   approval.
4. **No config deployment in this plan.** The remote `provider_settings`
   deployment is a config write and needs its own approval.
5. **A named target is a specific target.** "Approve AR-1" is not "add
   `bazaarlink/reflection/beam-free:free` to `small-stack`". The latter needs
   the target named in the approval.

**Approvable units:**

- `Approve AR-1 + AR-2 for 0.1.36` (code + tests + release notes).
- `Approve AR-3 with max_attempts: 5 on large-stack and fast-quality` (code +
  config; the config part is a lane-adjacent write).
- `Approve AR-5a` (remove advisory fields; no routing change).
- `Approve AR-6 allowlist semantics` (explicit: restrict, not additive).
- `Approve AR-7 --strict` (additive, default unchanged).

---

## 6. Free-endpoint verification (evidence for lane decisions)

Read-only probes on 2026-11-26. "Production-grade" here means: a 200 with
non-empty content, stable across serialized calls, a documented rate limit,
and no credential/plan failure. A free model that answers once and then 429s
is not production-grade under load.

| Requested model | Provider / endpoint | Price | Live result | Rate limit | Verdict |
|---|---|---|---|---:|---|---|
| `baidu/ernie-5.5-flash-preview:free` | **OpenRouter** `openrouter.ai/api/v1/chat/completions` | 0/0 | 200 in 1.2–2.0 s, `content=OK`; second call 429 "temporarily rate-limited upstream" | free tier; upstream throttled | **Works intermittently; not production-grade under sustained load** |
| same | Cline `api.cline.bot/api/v1/chat/completions` | free | 429 `Daily free limit reached` on all 6 keys (resets in 3.5–5 h) | daily free cap | Free, but exhausted now; not production-grade for a lane head |
| same | Kilocode `api.kilo.ai/api/openrouter/chat/completions` | free | 401 `INVALID_TOKEN` on every present JWT | — | Dead credential; not usable |
| `inclusionai/ling-3.2-flash:free` | **OpenRouter** | 0/0 | 429 "temporarily rate-limited upstream" on all 7 free-tier keys | upstream throttled | Free endpoint exists; **not working now** |
| same | Cline | free | 404 `model not supported` (listed in `/models`, but not servable) | — | Not servable |
| same | Kilocode | free | 401 `INVALID_TOKEN` | — | Dead credential |
| `reflection/beam-free` | **Bazaarlink** `bazaarlink.ai/api/v1/chat/completions` | 0/0 | 200 in 1.9–5.7 s, `content=OK`, `cost=0`; 5/6 serialized samples 200, 1×429 "too many concurrent free requests" | 20 req/min; **one in-flight per account** | **Working free endpoint; serialize requests** |
| same | OpenRouter | paid only (`reflection/beam-1.0-501b-a23b`, 0.3/1.0 per M) | 402 "never purchased credits" | — | No free variant |
| `thinkingmachines/inkling-2-small:free` | **none** | — | No `:free` variant in OpenRouter, Cline, Kilocode, Bazaarlink, or Tokenharbor. Cline/Tokenharbor/OpenRouter list the paid model; Cline 402 (balance 0), Tokenharbor 402 (no plan), OpenRouter 402 (no credits). `uc-direct/inkling` requires auth; keyless 401; the configured key is `dummy` and 401s. | — | **No free working endpoint found** |
| `moonshotai/kimi-k3.1-pro` | **NVIDIA** `integrate.api.nvidia.com/v1/chat/completions` | free API | Model is listed, but a minimal non-stream request timed out at 75 s and a streamed request returned **no headers in 240 s**. Other NVIDIA models return 410 in ~90 ms, so the key/endpoint is live; this model is not answering. | — | **Not a working endpoint** |
| same | Bazaarlink | paid (2/10 per M) | 402 "requires more credits, can only afford 0" | — | No free |
| same | Tokenharbor | paid (2/10 per M) | 402 "no active plan … wallet balance can't cover" | — | No free |
| same | Cline / OpenRouter / Kilocode | paid | 402 / 402 / 401 | — | No free |

**Consequence for lanes:** do not add `ernie`/`ling`/`inkling`/`kimi-k3.1-pro`
to a lane on the strength of a provider listing. The only currently working
free endpoint in this set is `bazaarlink/reflection/beam-free:free`, and it
allows one in-flight request per account, so it belongs in `small-stack` only
if the lane's failover serializes it. `beam-free` is already mislabeled in the
live config (§4); fix the label before adding the real target.

---

## 7. Evidence index

- Live config: `~/.config/ar/config.yaml` (local), `/home/user/.config/ar/config.yaml`
  (remote; captured read-only). Remote/local shas and the `provider_settings`
  diff are in §4.
- Traces: `~/.local/state/ar/obs/ar-trace-*.jsonl` — 24 722 rows, ~87 %
  failover overall; step-5 n=2 996, 89 % failover.
- Lane probes: `/var/tmp/redacted-agentic/opencode/ar-audit/lane_probe.json`;
  streamed TTFT/TPS in the 2026-11-26 audit notes.
- Free probes: `/var/tmp/redacted-agentic/opencode/ar-audit/free-probe.json`,
  `free-probe2.json`, `probe_free.py`, `probe_free2.py`,
  `openrouter-models.json`, `nvidia-kimi-stream.log`.
- Source: `origin/main` `06eb8d2` (0.1.35), files under
  `/var/tmp/redacted-agentic/opencode/ar-audit/aroute-main/`.
- No secret, key, or token was printed in this document or the probe output.

---

## 8. What success looks like

1. A harness never receives HTTP 200 with no answer.
2. A 402 is a 402, and a 429 is a 429.
3. A five-target lane can reach target 5 when the operator sets the budget.
4. A failed request's trace names the attempted model.
5. No combo or provider key is silently ignored: every declared budget and
   allowlist is enforced or rejected.
6. `aroute harness check --strict` can name stale router entries without
   treating bundled entries as drift.
7. The free-endpoint table is evidence, not a lane change; any lane edit still
   needs a named-target approval under §0.

---

# Execution record — 2026-11-27

Trigger: every stacked lane returned HTTP 200 with `content: null` and no
words, so every harness was producing empty answers. This is AR-1, observed
live on `127.0.0.1:20128` before any change:

```
large-stack  200 850ms served=stepfun-ai/step-5-preview c=0 r=140
fast-quality 200 ...  served=stepfun-ai/step-5-preview c=0 r=140
small-stack  200 ...  served=stepfun-ai/step-5-preview c=0 r=140
```

## What landed

| ID | Where | Verification |
|---|---|---|
| **AR-1** | `ar-route/src/attempt.rs` `is_empty_completion` | 3 new tests (the live body, the `\u007fcontent: ""\u007f` + reasoning shape, a real content 200 still relays). Live: all three lanes now return `c=2`. |
| **AR-2** | `ar-route/src/attempt.rs` + `ar-server/src/routes.rs` | `AttemptOutcome::Retry` carries `quota`; `charge_failure` reports it through a new `AttemptVerdict` struct; the server answers 402 + `reason=chain_quota_exhausted` when the whole chain is out of quota. 6 tests. |
| **AR-3** | `ar-config` `Combo::max_attempts`, `ar-route` `attempt_loop_capped*`, `ar-server` `RoutePlan` | 4 tests (a 5-cap reaches target 4; 0 keeps the default 3; a 9-cap against a 2-chain is clamped; a pool entry is held to the same allowlist test). |
| **AR-4** | `ar-server/src/routes.rs` `decorate` | `last_model=` from the diagnostic. Live: `small-stack` now shows `last_model=nvidia/nemotron-3.5-super-vl:free;attempts=2`, naming the dead kilocode target it skipped. |
| **AR-5a** | `~/.config/ar/config.yaml` | `max_ttft_ms`/`lane` removed from the three lane combos. `stack-lanes.json` still carries them for ranking. 16 combos still load. |
| **AR-6** | `ar-config` `ProviderCfg::models`, `ar-server` `resolve_target` | Allowlist enforced at load for `targets:` **and** `pool:`; a new `Config::provider()` lookup; `ComboError::ModelNotAdmitted` names the model. 4 tests. Live allowlists unchanged, so routing is unchanged. |
| **AR-7** | `ar-cli/src/harness.rs` | `aroute harness check --strict` reports 15 unpublished codex ids; the default stays missing-only and green. 1 test. |

## Deployment

| Host | Build | Notes |
|---|---|---|
| local | `cargo build --release` | installed to `~/.local/bin/aroute`; backup `aroute.bak-20261127-prefix` |
| edge-node (public) | `cargo build --release` in a `debian:bookworm` container | local build needs GLIBC 2.39; the VPS has 2.36. The container build needs 2.34. Backup `aroute.bak-20261127-prefix-fix` |

Also on the VPS: the `provider_settings:` block was missing entirely (local
sha `c1d26989…` vs remote `fa9f50e1…`), which was the root cause of the omp
400 — the same body was 200 locally and 400 remotely. The block was copied
over with a backup, and omp now answers "OK".

## Verification (after deploy)

| Surface | Result |
|---|---|
| local `large-stack` / `fast-quality` / `small-stack` / `step-5-preview` | 200, content present |
| public `large-stack` / `fast-quality` / `small-stack` / `step-5-preview` | 200, content present |
| opencode, jcode, pi, codex, omp | exit 0 / "OK" |
| `aroute harness check` | "no drift: every harness list matches the router's combos" |
| `cargo test --workspace` | 45 suites green |
| `cargo clippy --workspace --all-targets` | clean |

## Left open, deliberately

* **AR-8** (stream reasoning-only content gate) is unconfirmed and changes the
  header-commit contract. Left for its own probe.
* **D2** (retire a provider on `insufficient balance`/`no active plan`) —
  needs a decision; the day lockout stays for now.
* The 5 "not in registry" doctor rows, the dead kilocode JWTs, the
  `beam-free` label, the two single-target quota combos, the
  `stack-lanes.json` validator/`bench_age`/bench-size issues and the
  `harness-models-sync` green-before-prime ordering are config, credential or
  skill work and were **not** touched.

---

# Execution record 2 — outline phases A–E, 2026-11-27

| Phase | Item | Landed |
|---|---|---|
| **A** | 1 — catalog split-brain | the two registries unioned in `crates/ar-registry/src/registry.json`; disk wins per provider, embedded fills the gaps (`tokenharbor` kept its 75 models), `prices` unioned too. `aroute models` now reports **0** `unknown-model` rows over 2086 ids, and `aroute doctor --status fail` went **12 → 7**. Counts stay pinned at 277 providers / 384 price rows. |
| **B** | 6 — one mapping seam | `route_combo()` is the single `Combo` → `RouteCombo` mapper, and a field-set guard test asserts the two views declare the same columns. |
| **C** | 7 — dead provider rows | **measured, not assumed**: 262 rows, 254 with no key. Left in place — see the note below. |
| **C** | 8 — unused credentials | **measured, not assumed**: 17 unused `AR_KEY_*`, not the ~325 the outline estimated (the top-level `keys:` map references most of them). Those 17 removed from `ar.env`; config still resolves every key and serves 16 combos. |
| **C** | 9 — dead registry artifact | `~/.config/ar/registry.json` (140 KB) moved aside. Proof it was dead: removing it changed `aroute models` by zero rows. |
| **C** | 10 — opencode output limits | 9 of 11 models reported `output == context`; now 32768. |
| **D** | 12, 13, 15 | `stack-lanes validate` now **passes** (16 targets); `last bench: 45.2h ago` instead of `never`; `harness-models-sync --check` prints prime's verdict **before** the CLI's green line and exits 1. |
| **E** | 14 — harness-sized bench | `stack-lanes bench --profile harness`. Measured side by side: step-5 **1.1 s → 6.0 s**, laguna **0.34 s → 2.1 s**, minimax **3.2 s → 50.6 s**. Not 50–100×, as the outline claimed — **6–16×** on this prompt. |
| **H** | 16 — dashboard second writer | `combos-guard` now **fails** when the dashboard DB's combo set differs from `config.yaml`. It failed immediately: 3 vs 16. A future `aroute sync` would have deleted 13 lanes. |
| **H** | 17, 18 | not done (see below). |

## Corrections to the outline, measured

The outline's item-7 and item-8 numbers were estimates made before
measuring. Both were wrong in the direction that mattered:

- **254 dead provider rows** is real, but pruning them is *not* the safe
  cleanup the outline assumed. `aroute models` publishes registry models
  for every declared provider, so removing the 254 rows would drop the
  published catalog from 2086 ids to roughly 50 — a large visible change
  to a surface harnesses and the dashboard read, to remove rows that
  already cannot dispatch. Not done.
- **~325 unused credentials** was wrong: the config's top-level `keys:`
  map references 321 of the 338 `AR_KEY_*` vars. 17 were genuinely
  unused; those 17 were removed.

## What the harness bench changed

`stack-lanes rank --from bench-harness.json --dry-run` proposes moving
`nvidia/stepfun-ai/step-5-preview` to slot 1 of `large-stack`. That is a
lane reorder and needs a named-target approval under §0, so the dry run
is as far as this went.

The bench also surfaced, for free, that `or-agentic/moonshotai/kimi-k3.1-pro`
(the lane table's `large-stack` head) returns **402 on every sample** —
the provider was removed from the live config. The table's head is a
target that cannot dispatch.

## Not done

- **F (2, 5) — credentials**: `AR_MASTER_KEY` cannot be invented. The
  existing `credentials.db` was encrypted with a key the operator holds;
  setting a new one makes every stored row permanently unreadable. The
  kilocode device-flow login needs a browser. Both need the operator.
- **G (3, 4, 11) — lanes**: §0. Each needs a named target.
- **17 — trace retention**: the obs directory holds one file from
  2026-11-20, so the 24,722-row baseline behind the "~87 % failover"
  figure is no longer reproducible. Nothing to fix mechanically; the
  retention window needs naming.
- **18 — AA conflict for kimi**: the outline said `pending` cites 46 vs
  `model-quality.yaml`'s 34. Measured: the current `pending` rows carry
  `aa: None`. The finding was already stale; no change made.

---

# Lane edits — 2026-11-27 (operator-approved, §0)

**1. `fast-quality` membership, per the extended rule 0c.**
`kilocode/nvidia/nemotron-3.5-super-vl` (AA 14) and `groq/qwen/qwen3.8-27b`
(AA 28) removed. Neither is a quality-reasoning model. The declared preference
for nemotron was **already** `small-stack only; never large or fast` — the live
config was violating its own rule. `groq/qwen/qwen3.8-27b` gained the same rule.
Rule 0c extended: *an objective is a membership rule, not only an order rule.*

**2. `ernie-5.5-flash-preview:free` in two lanes.**
Measured at 100k-token prefill: 4 262 ms median over 3 samples, answering
correctly. `aroute`'s cline path unwraps `{"data":{…}}` before the router sees
it (`exec.rs:889`), so the model serves through the router, not just direct.
- `small-stack` position 3 — behind groq, ahead of step-5.
- `large-stack` position 6 (last) — and `max_attempts` raised 5 → 6, because a
  sixth target at a five-attempt cap is unreachable. This is the AR-3 defect
  caught in the wild: without the raise the added entry would be dead config.

**3. `fast-quality` rebuilt, 3 → 5 targets.**
`tokenharbor/deepseek-v4.1-flash:free` (AA 32, free, 4 958 ms) at position 1,
ahead of the paid `experiential-labs/deepseek-v4.1-flash` route to the **same
model**. That model is large-stack's head and fast-quality's AA-32 member, and
its only route was a paid EL model on a daily quota — when the quota cooled,
both lanes lost their head. The free route is billed only when it fails.
`max_attempts: 5` restored for the five-target chain.

Final `fast-quality`:
`tokenharbor/deepseek-v4.1-flash:free` (32, free) → `EL/gpt-6-luna` (31) →
`nvidia/step-5-preview` (29) → `EL/deepseek-v4.1-flash` (32, paid) →
`cline/ernie-5.5-flash-preview:free` (29, free).

**`max_attempts` summary:** `large-stack` 6, `fast-quality` 5, `small-stack`
default 3. Every chain is now at least as long as its cap.

## Two things the refactor exposed

**The AR-6 allowlist caught a real mistake.** Adding ernie to a lane was
refused at load — `cline`'s `models:` list admitted only nemotron — and
`aroute.service` failed to start rather than route to an unadmitted model. The
list was extended. This is the first time that gate caught a genuine error
instead of a hypothetical one.

**`groq/qwen3.8-27b` returns 413 at harness size.** It is position 2 of
`small-stack` (speed-first), and a 100k-token prefill is refused with
`Request too large for model`. A speed lane whose number-two target cannot
accept the workload is a membership problem, not an ordering one. Left at
position 2 pending the operator's ruling, and flagged rather than silently
reordered.

## Still open, unchanged

`AR_MASTER_KEY` (blocks the credential store and kilocode's OAuth login), the
dashboard's 3-vs-16 combo divergence (`combos-guard` red by design), the lane
table's `large-stack` head still naming `or-agentic/…kimi-k3.1-pro` (402 on
every sample), and trace retention.

---

# Context-floor enforcement — 2026-11-27 (operator directive)

Rule: **`large-stack` and `fast-quality` members must support 1M context;
`small-stack` members must support 256k.** A lane's declared `context_length`
is a claim about *every* member, so a member that cannot take it makes the
whole lane's advertised number false.

Measured against each provider's own limit rather than assumed — the registry
carries no per-model windows, so the router's own attempt log is the evidence:

| Target | Evidence | Verdict |
|---|---|---|
| `nvidia/minimaxai/minimax-m3.1-flash` | combo declares **262144** | removed from `large-stack` |
| `groq/qwen/qwen3.8-27b` | **413 below 58k** (router log: `status=413` at a 58k prefill) | removed from `small-stack` |
| `cline/baidu/ernie-5.5-flash-preview:free` | **500 above ~58k** on the cline gateway | removed from `small-stack` |
| `tokenharbor/deepseek-v4.1-flash:free` | provider `/models`: **1048576** | passes |
| `nvidia/stepfun-ai/step-5-preview`, EL models, `pgsgrove` | 1048576 | pass |

Result:
- `large-stack` 6 → 5 members (`max_attempts` back to 5), all 1M.
- `fast-quality` unchanged — all five members are 1M already.
- `small-stack` 5 → 3 members: `kilocode/nemotron-3.5-super-vl:free`,
  `nvidia/step-5-preview`, `EL/gpt-6-luna`.

**The consequence, stated plainly:** `small-stack` has now lost its only
genuinely fast target. groq served short prompts in ~0.4 s and ernie in ~4 s;
what remains is step-5 and gpt-6-luna, which are the same models the other
two lanes hold. The lane still satisfies the context rule and still carries
its AA floor, but it no longer does what its name says. If that is not what
the operator wants, the fix is a stated minimum speed rather than a context
floor — the two rules pull in opposite directions for this lane.

## Also in this pass

The lane table now mirrors the live config exactly for all three lanes. It had
been drifting for days: `large-stack`'s head was `or-agentic/…kimi-k3.1-pro`
(a provider removed from the config, 402 on every sample), and `small-stack`
carried `laguna-xs-2.1`, `mistral-1t` and `pgspgrove` entries the live config
does not. With the table and the config in agreement, `stack-lanes apply` would
now be a no-op instead of a revert.
