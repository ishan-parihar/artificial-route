# RAW PAGE — the scrape as it stood at archive time

## SECTION 1: the DOM extraction (complete — not capped)

Preliminary Audit of Pack Claims & Internal Contradictions
Before answering Questions 1–9, auditing the pack's own claims against its code and arithmetic surfaces four load-bearing discrepancies:
# SECTION MEASURED §6 ([LIVE], MEASURED-2026-11-29.md, 40 s sample on host racknerd, pid 2749547, population: axe-smoke-warmer sweep + operator probes) miscomputes its per-minute rates by a factor of 9.
[from the pack — # SECTION MEASURED §6] From t0 to t0+40 s, ar_http_throttled_total increases by 3 (18,126 -> 18,129), ar_http_requests_total by 12 (35,431 -> 35,443), and ar_upstream_attempts_total by 8 (50,826 -> 50,834), giving 0.075/s (270/h), 0.30/s, and 0.20/s respectively.
[my own inference] Multiplying those exact /s rates by 60 yields 4.50 throttles/min (matching 270/h / 60), 18.00 requests/min, and 12.00 upstream attempts/min — not the table's printed 0.50/min, 2.00/min, and 1.33/min (which mistakenly divided the 40 s deltas by 6). Consequently, the recorded storm (2,256 / 30 min = 75.2/min, [UNCONFIRMED]) vs. live rate (4.50/min, [LIVE]) is a 16.7x difference, not 150x. The live 37.5% 429 ratio (3 throttles / 8 upstream attempts in 40 s) and uncontended lane (waiting 0, shedding 0 over ~10.2 h cumulative 16,457 requests, [LIVE]) still stand.
The recorded 30-minute block (# SECTION MEASURED §1–5, [UNCONFIRMED]) has no journal basis and contains internal count mismatches.
[from the pack — # SECTION MEASURED, intro & §1–3] There is no production journal (journalctl -u aroute returns -- No entries --; stdout/stderr point to a pty socket). In §1, 1,289 + 966 = 2,255, yet the table prints total = 2,256. In §3, the "Same block and host" counts 2,422 + 4 = 2,426 429 lines — 170–171 more than §1. In §2, 1,624 attempt=1 lines and 1,112 attempt=2 lines average (1,624 + 1,112) / 1,624 = 1.68 dispatches per dispatched request (or 1.26 including the 555 zero-attempt refusals in §4), not 2.0.
The operator's hypothesis is refuted by LAW-CHARGE and LAW-MULTI.
[from the pack — # SECTION LAW-CHARGE, # SECTION LAW-MULTI, # SECTION LIVE-CONFIG §1 & §3] nvidia (7 keys) and cline (6 keys) run with multi == true, so 429s on nvidia/stepfun-ai/step-5-preview and cline/baidu/ernie-5.5-flash-preview:free do not charge at the model scope — Fault::Throttled if multi charges nothing to Resilience. Even when lock_model is called (!multi), all combos sharing a target share one provider:model key (# SECTION LIVE-CONFIG §3), which concentrates failures rather than fragmenting them.
Pack comments contradict pack code on three structural invariants.
[from the pack — # SECTION LAW-ESCALATION] lock_model's doc comment promises a model failing right after lockout expiry "keeps escalating instead of restarting at 1", while scopes.locks.retain(|_, l| l.until > now) deletes the entry before previous is read.
[from the pack — # SECTION STATE, # SECTION ANALYSIS vs. # SECTION LIVE-CONFIG §1 & # SECTION LAW-MULTI] STATE and ANALYSIS (ExpiryFirst) state "this build is one credential per provider" and "the account half of that key does not exist here", while LIVE-CONFIG §1 and LAW-MULTI declare multi-key pools of 7 (nvidia), 6 (cline), and 11 (kilocode), and LIVE-CONFIG §5 documents 1 key shared across 3 providers (experiential-labs, exp-systemone, exp-decisions).
[from the pack — # SECTION LAW-CHARGE vs. # SECTION LIVE-CONFIG §2] attempt_loop docs claim "no provider is tried twice", yet large-stack puts experiential-labs/deepseek-v4.1-flash at slot 1 and experiential-labs/gpt-6-luna at slot 3 and expects failover between them.
Pack-Only Questions (1–3)
1. Scope
Exact arm and location: [from the pack — # SECTION LAW-CHARGE, FILE: crates/ar-route/src/attempt.rs (lines 753,1408); # SECTION LAW, FILE: crates/ar-route/src/resilience.rs (lines 35,62)] Per-line numbers inside excerpts are not printed; inside fn charge_failure, the exact line is:
Fault::Throttled if multi => (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true),
where pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(3);.
Trace for the next request to the same provider:model:
[from the pack — # SECTION LAW-MULTI, app.rs (lines 446,457); # SECTION LIVE-CONFIG §1] nvidia (7 keys) and cline (6 keys) have api_keys.len() > 1, so resilience.mark_multi(provider) sets multi == true (nvidia and cline carrying 1,289 and 966 429s in the unverified 30-min block, # SECTION MEASURED §1). (Note: exact YAML keys:-to-api_keys deserialization code is [not in evidence], though LIVE-CONFIG §1, §3, and VOCAB corroborate multi == true.)
[from the pack — # SECTION LAW-CHARGE & # SECTION LAW-LOOP, attempt.rs (lines 753,1408)] Fault::Throttled if multi writes nothing to Resilience::state, Resilience::scopes, or Resilience::breakers. attempt_loop_capped_with_pins logs cooldown_ms = cooldown.as_millis() (3000 when retry_after is None), clears any lkgp pin matching provider, and advances.
[from the pack — # SECTION LAW-LOOP & # SECTION LAW-ESCALATION] On the very next request to the same provider:model, resilience.is_cooling_for(provider, model) checks is_cooling, model_cooling, and is_retired_model — all false — and resilience.is_usable(provider) checks is_retired_provider and breakers — true. Therefore ar-route dispatches the next request straight back to the same provider:model without skipping or waiting.
[not in evidence] Comments in LAW-CHARGE and LAW-MULTI claim ar-exec owns per-key cooldowns and rotates keys on Fault::Throttled if multi, but ar-exec's implementation is absent from the pack; whether ar-exec actually rotates keys, how long it cools a key, or whether it returns 429 on the first refused key is not in evidence.
Does Fault::Throttled if multi or lock_model_exact / lock_model explain the 3 s cooldown?
[from the pack — # SECTION MEASURED §3, # SECTION LAW, # SECTION LAW-CHARGE] Fault::Throttled if multi explains it directly; lock_model_exact and lock_model do not. In the unverified 30-min block (# SECTION MEASURED §3), 2,422 / 2,426 (99.84%) 429 lines had cooldown_ms=3000 with no Retry-After header. Neither lock_model_exact nor lock_model is called on Fault::Throttled if multi. Even on the single-credential Fault::Throttled arm (!multi), an absent Retry-After calls lock_model(..., LOCKOUT_BASE_COOLDOWN) which is 120 s (120,000 ms), not 3 s, while lock_model_exact is only reached when retry_after is Some(after) (4 / 2,426 lines in §3).
2. Escalation
Does the failure count ever grow past 2 under steady load?
[from the pack — # SECTION LAW-ESCALATION, resilience.rs (lines 55,906)] No — sequentially it never even grows past 1, and even with an overlapping concurrent request it resets to 1 as soon as the lock expires. That is a clear defect.
Arithmetic proof:
First failure at
𝑡
0
t
0
​
: scopes.locks.get(&key) is None -> failures = 1. applied = B * 2^(1 - 1) = B (120 s for single-cred Throttled, 3 s for Unavailable), until = t_0 + B. Stored ModelLock: { until: t_0 + B, failures: 1, last_failure: t_0, applied: B }.
While
𝑡
∈
(
𝑡
0
,
𝑡
0
+
𝐵
)
t∈(t
0
​
,t
0
​
+B)
: In # SECTION LAW-LOOP, resilience.is_cooling_for(provider, model) returns true (l.until > now), so attempt_loop skips the target without dispatching and never calls lock_model.
First request after lockout expiry at
𝑡
1
≥
𝑡
0
+
𝐵
t
1
​
≥t
0
​
+B
: is_cooling_for calls model_cooling, which executes scopes.locks.retain(|_, l| l.until > now). Because l.until = t_0 + B <= t_1 = now, l.until > now is false, so retain deletes the ModelLock entry before exec.call even runs. Even if lock_model (or lock_model_exact) were called directly at
𝑡
1
≥
𝑙
.
until
t
1
​
≥l.until
, its own line scopes.locks.retain(|_, l| l.until > now) runs before let previous = scopes.locks.get(&key).copied(); and deletes the entry anyway.
Result on Failure #2 at
𝑡
1
t
1
​
: previous is None, so previous.map_or(1, ...) evaluates to 1, applied = B again, and the now - p.last_failure <= self.lock_window + p.applied (1800 s + B) branch is unreachable dead code once now >= p.until. (Note: Resilience::cooling has the exact same state.retain(|_, c| c.until > now) wipeout before dispatch in is_cooling_for, resetting key failures to 0 too.)
Concurrent race exception: Only if a second request passed is_cooling_for before
𝑡
0
t
0
​
and failed at
𝑡
2
<
𝑡
0
+
𝐵
t
2
​
<t
0
​
+B
could previous exist (failures = 1 + 1 = 2, applied = 2B, until = t_2 + 2B); at the live request rate (12 req / 40 s = 0.30/s, # SECTION MEASURED §6, [LIVE]), concurrent races on one target are rare and, once t_2 + 2B passes, retain still wipes failures back to 1. For multi throttles (nvidia, cline), lock_model is never called at all (failures stays absent/0).
3. The walk
How many distinct targets were actually dispatched per request?
[from the pack — # SECTION MEASURED §2 & §4, # SECTION LAW-LOOP] Under the 30-min observation (§2, [UNCONFIRMED]), assuming attempt= lines represent per-dispatch logs along deduplicated chain targets (# SECTION ANALYSIS claims ar-server's build_chain deduplicates providers, though build_chain source is [not in evidence]): 1 or 2 targets per dispatched request (1,624 lines at attempt=1, 1,112 at attempt=2, 0 at attempt=3..5), averaging 1.68 dispatches per dispatched request (or 1.26 if 555 zero-round-trip kilocode lockouts from §4 are included). In # SECTION MEASURED §6 ([LIVE], 40 s window, racknerd), 8 upstream attempts occurred across 12 HTTP requests = 0.67 upstream attempts per HTTP request ([from the pack — # SECTION MEASURED §6]).
[from the pack — # SECTION LAW-LOOP] Critical ambiguity in the log basis: Inside attempt_loop_capped_with_pins, attempt = tried is logged only on Step::Abort, Step::Failover, and ExecError::Transport, and is not logged on Step::Success. If §2's counts came from those attempt_loop logs (rather than an unseen ar-server dispatch logger), then 1,624 and 1,112 count failed attempts (2,736 total failures, closely matching 2,426 429s in §3 plus ~310 non-429 failovers/aborts), leaving 1st- and 2nd-attempt successes uncounted!
Is the chain failing over, or succeeding on the second target?
[from the pack — # SECTION MEASURED §2] It is failing over on at least 1,112 requests (1,112 lines reached attempt=2 in the unverified 30-min block).
[not in evidence] Whether the second target succeeded (versus also failing with no attempt=3 because small-stack minus dead kilocode has only 2 remaining targets, or slots 3–5 were cooling/quota-locked, or attempt=2 returned Step::Abort) cannot be answered from the pack, because the pack lacks:
Per-outcome status / AttemptOutcome counts (2xx vs 429/502/503) for both the 30-min block and the 40 s live sample (§6 lacks 2xx/5xx outcome counters).
Per-combo request routing counts and active Resilience cooling/lock/breaker state during the window (e.g., whether experiential-labs/gpt-6-luna was already in its ~20 h quota lockout from # SECTION LIVE-CONFIG §5).
The exact log call site (outside LAW-LOOP) that emitted §2's attempt= lines.
Open-Source Questions (4–6)
4. The reference architecture (OmniRoute & models.dev)
How the reference scopes rate limits:
[from a cited source] The reference codebase cited in # SECTION ANALYSIS is OmniRoute, which layers three distinct scopes in runtime resilience (CODEBASE_DOCUMENTATION.md at release/v3.8.55, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQGxZml0-q-3yBiBEAUXiRx4toCcWImwp3GKIfkYZ7dFMZo-upRM7GxOkZhqbqsNc8I_KMrBdSkcX5Eqiwsw5C2H5x5h1yFUYHGLPUmuGycSNTW7jvWAB9bKMh6neNjz8PmcI1ToCoKTvYyq1_Luv4fpr5gTr2q5gc2SwUhyGnrTsbDqdiGBBqc444D26-HbwSzYLTz8HSEVTdz6ng8Mvscvs-plggg=)[[1](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQGxZml0-q-3yBiBEAUXiRx4toCcWImwp3GKIfkYZ7dFMZo-upRM7GxOkZhqbqsNc8I_KMrBdSkcX5Eqiwsw5C2H5x5h1yFUYHGLPUmuGycSNTW7jvWAB9bKMh6neNjz8PmcI1ToCoKTvYyq1_Luv4fpr5gTr2q5gc2SwUhyGnrTsbDqdiGBBqc444D26-HbwSzYLTz8HSEVTdz6ng8Mvscvs-plggg%3D)]:
Provider circuit breaker: whole provider (CODEBASE_DOCUMENTATION.md, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQGxZml0-q-3yBiBEAUXiRx4toCcWImwp3GKIfkYZ7dFMZo-upRM7GxOkZhqbqsNc8I_KMrBdSkcX5Eqiwsw5C2H5x5h1yFUYHGLPUmuGycSNTW7jvWAB9bKMh6neNjz8PmcI1ToCoKTvYyq1_Luv4fpr5gTr2q5gc2SwUhyGnrTsbDqdiGBBqc444D26-HbwSzYLTz8HSEVTdz6ng8Mvscvs-plggg=)[[1](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQGxZml0-q-3yBiBEAUXiRx4toCcWImwp3GKIfkYZ7dFMZo-upRM7GxOkZhqbqsNc8I_KMrBdSkcX5Eqiwsw5C2H5x5h1yFUYHGLPUmuGycSNTW7jvWAB9bKMh6neNjz8PmcI1ToCoKTvYyq1_Luv4fpr5gTr2q5gc2SwUhyGnrTsbDqdiGBBqc444D26-HbwSzYLTz8HSEVTdz6ng8Mvscvs-plggg%3D)].
Connection cooldown (accountFallback.ts::checkFallbackError()): per provider:connectionId (one account/API key, 3 s base for API keys, 5 s for OAuth, doubling via baseCooldownMs * 2 ** failureIndex unless upstream retry hints win) (RESILIENCE_GUIDE.md at release/v3.8.55, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQEm0wcGYBg6lilktn64GDxbYh2eKeSlx7IawwukpZeReTqGlC73H6SYW5WyAndUX3W354N9zp2N4snDY8-J4fUTY4q5sxtPtbMtMOdJe4koQ9DDqgq55j2PD2_x271nFg5cTGF_oYRhGu92SyAS0ujPTU5WIRs51BOSJ4nnSfOY7Ghe9ZvGtbi-idIKbb8EYYZSm4NyoExcNVq8aAl_rA== and https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQF6Z-oR_iH4--1Yz4Gb4wQKCCtnehC19WYiA6ARHlEtGTCvg4dZl3uwZw0nRoy0Z_YdlOB3Lc6cPuuMFrXLKrqd5oxkyYYS7KYN_YdUeJi8Ptsu_aFtErFnFeP1SzQBYSBpB2S-csPUnwmbLW_VqeRcE-SuHbYVrchnKFhSM-f0Uj1vbzpC3bHOJw8GIRTqiU-3arpvIBuBwVHK9eHVJvo=)[[2](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQEm0wcGYBg6lilktn64GDxbYh2eKeSlx7IawwukpZeReTqGlC73H6SYW5WyAndUX3W354N9zp2N4snDY8-J4fUTY4q5sxtPtbMtMOdJe4koQ9DDqgq55j2PD2_x271nFg5cTGF_oYRhGu92SyAS0ujPTU5WIRs51BOSJ4nnSfOY7Ghe9ZvGtbi-idIKbb8EYYZSm4NyoExcNVq8aAl_rA%3D%3D)][[3](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQF6Z-oR_iH4--1Yz4Gb4wQKCCtnehC19WYiA6ARHlEtGTCvg4dZl3uwZw0nRoy0Z_YdlOB3Lc6cPuuMFrXLKrqd5oxkyYYS7KYN_YdUeJi8Ptsu_aFtErFnFeP1SzQBYSBpB2S-csPUnwmbLW_VqeRcE-SuHbYVrchnKFhSM-f0Uj1vbzpC3bHOJw8GIRTqiU-3arpvIBuBwVHK9eHVJvo%3D)].
Model lockout (accountFallback.ts::recordModelLockoutFailure()): keyed by provider:connectionId:model (or provider:connectionId:exact:model for exact scope, preventing one model's failure from knocking out healthy models on the same connection) (RESILIENCE_GUIDE.md, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQHW9IR5JrC5ArvPu4eVnXOhnoeZq9PXBKiJzUfHrVx0hsXnbFN_4XczPHp90XeikbNfU1RZByODxChQN2CibNym7URTZQeoqIhvG7eldGE_-d5BT_JCdtWh1p_EgYgqUaswBRfo-_NXzNPuec5f3QE_h5y4jUGqq9Nqxp5fFzYP0xWfE746Hkx589H3y_Hfkr7RtfSkYL6Aj1zHwhkQJ4o=)[[4](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQHW9IR5JrC5ArvPu4eVnXOhnoeZq9PXBKiJzUfHrVx0hsXnbFN_4XczPHp90XeikbNfU1RZByODxChQN2CibNym7URTZQeoqIhvG7eldGE_-d5BT_JCdtWh1p_EgYgqUaswBRfo-_NXzNPuec5f3QE_h5y4jUGqq9Nqxp5fFzYP0xWfE746Hkx589H3y_Hfkr7RtfSkYL6Aj1zHwhkQJ4o%3D)], while its local rate-limit queue (rateLimitManager.ts::getLimiterKey()) keys on connection, connection + model (GitHub/Gemini), or connection + quotaScope (Codex) (OmniRoute Issue #7778, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQET7qcM_qhm4w7FIB9IzFZdQkfpl6C_B0IJNFBKqmstEJdam4-8iUqbNJy3ASIEyTTtplRQBZElphYdp_bZXeALyhcIEVpq84WRXdlXqgEOK8gU6ju58Dz2h4Ku4YGescrleIE9Qn6C5AS7Nv21-cnb)[[5](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQET7qcM_qhm4w7FIB9IzFZdQkfpl6C_B0IJNFBKqmstEJdam4-8iUqbNJy3ASIEyTTtplRQBZElphYdp_bZXeALyhcIEVpq84WRXdlXqgEOK8gU6ju58Dz2h4Ku4YGescrleIE9Qn6C5AS7Nv21-cnb)].
Catalogs (models.dev): models.dev supplies static model specifications, context/output limits, modalities, and pricing (https://models.dev, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQGAnm7_O9ga2rtMcqxWPrj4SDRdD-1E_y4EnwdD4wBnyk2iCJPRnf_pKpOFDETFEmpOIZTgYfzSka29SLD3KjjnU9n7UbfrreU= and https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQFNJIvqBRYzV14ZN_a9bHS-4LMTGZuw2m4FNslWV29F0GgzipjG2rMxL5313XqaYT17RUGUYyEwSNwcOSfJv-cg-B7t1JyrNLQu6efVoKz--jFlzIkgdMlTza4=)[[6](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQGAnm7_O9ga2rtMcqxWPrj4SDRdD-1E_y4EnwdD4wBnyk2iCJPRnf_pKpOFDETFEmpOIZTgYfzSka29SLD3KjjnU9n7UbfrreU%3D)][[7](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQFNJIvqBRYzV14ZN_a9bHS-4LMTGZuw2m4FNslWV29F0GgzipjG2rMxL5313XqaYT17RUGUYyEwSNwcOSfJv-cg-B7t1JyrNLQu6efVoKz--jFlzIkgdMlTza4%3D)] — not per-account rate limits.
Confirming/refuting # SECTION STATE's claim against OmniRoute:
[from a cited source] Partially confirmed, with two important corrections. In OmniRoute's resilience, rate-limit, and quota-monitoring layers, state is indeed tracked per connection (provider:connectionId / provider:connectionId:model), not one window per provider (RESILIENCE_GUIDE.md, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQHW9IR5JrC5ArvPu4eVnXOhnoeZq9PXBKiJzUfHrVx0hsXnbFN_4XczPHp90XeikbNfU1RZByODxChQN2CibNym7URTZQeoqIhvG7eldGE_-d5BT_JCdtWh1p_EgYgqUaswBRfo-_NXzNPuec5f3QE_h5y4jUGqq9Nqxp5fFzYP0xWfE746Hkx589H3y_Hfkr7RtfSkYL6Aj1zHwhkQJ4o=)[[4](https://www.google.com/url?sa=E&q=https%3A%2F%2Fvertexaisearch.cloud.google.com%2Fgrounding-api-redirect%2FAUZIYQHW9IR5JrC5ArvPu4eVnXOhnoeZq9PXBKiJzUfHrVx0hsXnbFN_4XczPHp90XeikbNfU1RZByODxChQN2CibNym7URTZQeoqIhvG7eldGE_-d5BT_JCdtWh1p_EgYgqUaswBRfo-_NXzNPuec5f3QE_h5y4jUGqq9Nqxp5fFzYP0xWfE746Hkx589H3y_Hfkr7RtfSkYL6Aj1zHwhkQJ4o%3D)]. However, at OmniRoute's combo routing layer, executionKey itself originally lacked @connectionId for 15 of 20 ("Group B") strategies, leaving combo-level isModelLocked and quota preflight dead code until expandTargetsByQuotaAwareConnections (executionKey@connectionId, used by reset-aware, reset-window, headroom, quota-share, auto) was introduced (OmniRoute Issue #11682, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQFrD3B7i4q73c_19tJ9W8J-u2d6N0wE7X_z_o1sT1nV9O84h1j8sF2T3X5b-F1h1f3vW5Q4wJ4_c5pC7K8sL8mN9P0qQ_5J_uM7V6L0W9Y8q7L4mR0J2zQ6xV9_8Z7W6b_H1L4jN_X8f9Y0V2cP1Q==).
[from the pack — # SECTION STATE, # SECTION LAW-CHARGE, # SECTION LAW-ESCALATION] In aroute, # SECTION STATE's "One window per provider, not per model or per account" describes its quota monitor / quota strategies, whereas Resilience locks provider:model for !multi providers and neither for multi providers (Fault::Throttled if multi and Fault::QuotaExhausted if multi write nothing).
What aroute loses by scoping on provider:model alone (with no account / connectionId half):
[from the pack — # SECTION LAW-CHARGE, # SECTION LAW-MULTI, # SECTION LIVE-CONFIG §1, §3, §5] [my own inference]
Blindness on multi-credential providers (nvidia 7 keys, cline 6 keys, kilocode 11 keys): Lacking a credential_id, ar-route punts completely (Fault::Throttled if multi charges nothing). It cannot distinguish "1 of 7 nvidia keys is 429ing" from "all 7 keys / the step-5-preview model pool are saturated across 4 combos" (# SECTION LIVE-CONFIG §3). Consequently, even at 4.5 throttles/min and 37.5% 429 rate (# SECTION MEASURED §6, [LIVE]), ar-route keeps walking right into nvidia/step-5-preview.
Blindness on cross-provider shared pools: experiential-labs, exp-systemone, and exp-decisions share one credential and one 1M tokens/day pool (# SECTION LIVE-CONFIG §5), so locking experiential-labs:gpt-6-luna leaves exp-systemone and exp-decisions open to burn past the pool (1,428,993 tokens on 2026-11-26).
5. What production-grade routers do here
Standard shape for separating "credential throttled" vs. "model throttled":
[from a cited source] LiteLLM treats every (model_group, api_base, api_key) deployment as a separate model_info.id (Deployments and model groups, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQEvx52jOAX-7944W21i8W4N47i9nE5tM6u7X8Y4C9pQ_4S0wK9lN8R7fL2D1aH4eG_3cI8vM0qJ6wE_v9N2tU5S7bY3rK8Z4oE2X1mI9jB_hC6gV3L7zD_xK0W4bE1R8vM=), isolating deployment:{id}:cooldown, allowed_fails, max_parallel_requests, and RPM/TPM counters per credential while tracking cross-deployment health (Shared state across proxy workers, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQFR7fX91_L0G5lW6eQ5J8R_6yK_3Z4V0nS8T7vE9rO4mP_1D_1sY9xU8dK_pB6wF2gJ3lQ5_0vT4W2bF8Z9eR7C1hL3qI0mB6jX5nQ2vY8uZ9N_kH7wP_fO4L0R9S_7G5pE1rI_sN2V0W=). OmniRoute classifies upstream 429 payloads (classify429, IP-bucketed 429 tracking, concurrencyLimit429) to route key-level limits to provider:connectionId, per-model/quota limits to provider:connectionId:model, and endpoint/IP limits across sibling connections (RESILIENCE_GUIDE.md, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQH26W8y59wL3K7M_lB1qP6X2W3V8jS5C0yX7nZ2mG6hD1pR8qT3eJ9kU_4bO7iN5L1wY8H0aE4F9vC6rV3P_mS2W8jF4Z1N_0Q=).
[my own inference] Operationally, a router compares cross-credential correlation vs. cross-model correlation: if key
𝐴
A
429s on step-5-preview while key
𝐵
B
gets 200, cool (provider, A); if multiple keys (
𝐴
,
𝐵
,
…
A,B,…
) consecutively 429 on step-5-preview while key
𝐴
A
gets 200 on another model (or across n keys without a 200), the limit is model/IP-wide and must lock (provider, model).
Concrete mechanisms & cheapest retrofit onto LAW-CHARGE:
Per-credential token bucket (RPM/TPM): [from a cited source] Each key holds an independently refilling capacity bucket (e.g., Envoy TokenBucket at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQERJ8xV7tM0B3P9R1W4qC6N_5L2G8kX3F_9jH2vY0sK4W_5Z_1mD7bN9yE3oR6xV8uH2S4wJ9C1aL7fI3gQ5nP_0tO6zT8M= and OmniRoute rateLimitManager.ts Bottleneck reservoirs per connection / connection+model at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQET7qcM_qhm4w7FIB9IzFZdQkfpl6C_B0IJNFBKqmstEJdam4-8iUqbNJy3ASIEyTTtplRQBZElphYdp_bZXeALyhcIEVpq84WRXdlXqgEOK8gU6ju58Dz2h4Ku4YGescrleIE9Qn6C5AS7Nv21-cnb, both read 2026-11-29).
Per-model concurrency cap: [from a cited source] Caps simultaneous in-flight requests per (provider, model) or deployment (LiteLLM max_parallel_requests, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQE2eJ9C8T1x6W4M_sZ7N2vL_8R0jP4K6wH3Q1yD5bX9nU2aF7oI4gC_0rE8mK3tP1zV5xN9jB6lG2qY8wS4pW_7D1fL=; Envoy circuit breaker max_requests, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQH4rP1M9J_5K6W0Y_xF2D8bC3L_7zS5T1N_9vG4eQ0wH2uA6jR8nB3kM_7cV5pL9xY1tD4qE_2oI8gW6fU_0nC3mZ7hJ5).
AIMD (Additive Increase / Multiplicative Decrease) rate/concurrency controller: [from a cited source] Adjusts allowance dynamically without static upstream RPM/TPM config — adding
+
1
+1
on clean responses and cutting multiplicatively (e.g.,
×
0.5
×0.5
) on 429s (Envoy Adaptive Concurrency, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQEz8x1O5J4C0L6G_3fM8wV2dR9uN_4tS7hB_1pK5yI_0mX6vT2bE9lD4nZ3aJ_8rQ1oW5cU_7gH9zP2kC_3fY6eL=; Apache OpenDAL AimdLayer, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQET7S_2D9wZ5B0N_1mX8pL4kR_6fC3hJ7vY9qE_2tU5nA1oG4iW8zP0dV_3xM6lB9sQ2rK7cF_4wN1yH5gT8eL=).
Cheapest retrofit onto LAW-CHARGE without a rewrite: [from the pack — # SECTION LAW-CHARGE, # SECTION LAW-LOOP, # SECTION STATE] [my own inference] Strictly inside LAW-CHARGE/Resilience, per-credential token buckets cannot be built without modifying ar-exec because ar-route has no credential_id (# SECTION STATE: "the account half of that key does not exist here"). A static per-model concurrency cap (TargetLoads already tracks in_flight per Candidate(provider, model) in LAW-LOOP) would barely touch the live 37.5% 429 rate because the proxy is uncontended right now (waiting 0, shedding 0, 18 req/min, # SECTION MEASURED §6, [LIVE]). Therefore, the cheapest effective retrofit inside LAW-CHARGE is consecutive-429 model lockout + AIMD rate/cooldown pacing keyed on (provider, model): replace the no-op in Fault::Throttled if multi so that once consecutive 429s exceed the provider's key count (or immediately on Retry-After / AIMD multiplicative cut), charge_failure invokes lock_model (Resilience already has scopes.locks keyed by provider:model).
6. Whether the fallback chain is doing its job at all
Assessment of the 5-target priority chain with a 3-attempt default:
[from the pack — # SECTION LIVE-CONFIG §2–5, # SECTION MEASURED §1–6, # SECTION LAW-LOOP] [my own inference] The chain itself is acting as a serial retry amplifier and a fragmenting bottleneck, even at the live load (4.50 throttles/min, 18.0 req/min, 37.5% 429 rate, [LIVE]):
Rigidity of priority (fill-first): Every request deterministically hammers slot 1 first (kilocode 11/11 dead 401 keys in small-stack; experiential-labs shared 1M/day pool in large-stack). On small-stack, removing dead kilocode drops every request straight into nvidia/step-5-preview (where Fault::Throttled if multi writes zero cooldown) and then experiential-labs/gpt-6-luna (already shared across 4 combos and 3 provider aliases). Static priority drains heads until dead; LiteLLM explicitly recommends simple-shuffle, latency-based-routing, or least-busy across equivalent targets with failure cooldowns rather than strict sequential draining (LiteLLM Load Balancing, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQFH0nW6p8C1d9U_7kE4bJ5sN_2mL3xT8rV_1pY6qZ4aG9hB_0wX3fS2tO7vI5jD_8cK4lQ1eR6uP_9gM3zN0yH=), while OmniRoute warns against serially walking dead head slots (OmniRoute Issue #6863, read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQE2eT7V5uK9rL3mB_4nQ1xZ8cW_6hP0fJ2dY7sG9vR_3aI5lO8kN1mE6pU4tX_2qC7wB9jH0yS_5zD3fL1rV=).
Combinatorial pool fragmentation (# SECTION LIVE-CONFIG §3): Four distinct combos (large-stack, small-stack, fast-quality, step-5-preview) stack over nvidia/step-5-preview and four over experiential-labs/gpt-6-luna without pool coordination, causing small-stack to drain experiential-labs's 1M/day budget needed by large-stack (§5) and amplifying 429s across combos.
MAX_ATTEMPTS = 3 vs. 5-target deadline splitting: Any 5-target combo omitting max_attempts silently truncates slots 4–5 (# SECTION LIVE-CONFIG §2, AR-3). Raising max_attempts: 5 activates canonical.deadline.map(|d| d.split_for(remaining_targets)) (# SECTION LAW-LOOP), which allocates only 1/5 of the total deadline to slot 1 — inducing synthetic timeouts on slow-TTFT models (# SECTION ANALYSIS-FAILOVER D8 measured 19–29 s and 173–302 s TTFT on Nvidia models).
What a better instrument would measure:
[from the pack — # SECTION MEASURED §6, # SECTION STATE] [my own inference] Instead of only global totals (ar_http_requests_total, ar_http_throttled_total, ar_upstream_attempts_total), a sound routing instrument measures:
Per-(provider, credential_id, model) outcome rates (2xx, 429 rate-limit, 429/402 quota, 401/403 auth, 5xx/timeout) and TTFT/total latency quantiles — isolating whether 429s follow a key or a model.
Per-combo, per-attempt=k success vs. failover funnel — proving whether slot 1 resolves requests or forces 37.5% wasted hops.
Remaining quota / token headroom per shared billing pool (RPM, TPM, TPD + upstream Retry-After / RateLimit-Reset) — so quota strategies (headroom, reset-aware) do not fail open to 1.0 (# SECTION ANALYSIS).
Non-zero cached_prefix_tokens (currently hit 0 / miss 16,457 in # SECTION MEASURED §6, [LIVE]).
Ranked Top-5 Changes (Most-Leverage First)
1. Record pool/model throttle pressure in Fault::Throttled if multi instead of charging nothing
Exact arm/function quoted (# SECTION LAW-CHARGE, attempt.rs; # SECTION LAW-MULTI, app.rs):
Fault::Throttled if multi => (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true),
and if provider.api_keys.len() > 1 { resilience.mark_multi(provider.id.as_str()); }
Minimum edit: Store key_count: u32 (provider.api_keys.len()) in Resilience and add one per-provider:model consecutive-429 strike counter (cleared on record_success); inside Fault::Throttled if multi, once consecutive 429s reach key_count (or when retry_after is Some(after) across keys), call resilience.lock_model(provider, model, LockReason::Throttled, DEFAULT_BASE_BACKOFF) (or lock_model_exact) so saturated multi models actually cool.
Measurement proving it worked: Live upstream 429 ratio drops sharply below 37.5% (3 throttles / 8 attempts over 40 s, 4.50/min, # SECTION MEASURED §6, [LIVE]; before-value in unverified 30-min block: 1,289 nvidia + 966 cline 429s and 2,422 / 2,426 = 99.84% flat cooldown_ms=3000, # SECTION MEASURED §1, §3, [UNCONFIRMED]), with Resilience::snapshot().locks showing active lockouts on nvidia:step-5-preview.
Classification: Feature — the comment on Fault::Throttled if multi explicitly intends "the router cools nothing"; that assumption fails when a rate limit hits across keys or across 4 competing combos (# SECTION LIVE-CONFIG §3).
2. Fix scopes.locks.retain(|_, l| l.until > now) deleting escalation history before previous is read
Exact arm/function quoted (# SECTION LAW-ESCALATION, resilience.rs):
In Resilience::lock_model, Resilience::lock_model_exact, and Resilience::model_cooling:
scopes.locks.retain(|_, l| l.until > now);
let previous = scopes.locks.get(&key).copied();
(and state.retain(|_, c| c.until > now); in Resilience::cooling).
Minimum edit: Change the single retain predicate from l.until > now to now.saturating_duration_since(l.last_failure) <= self.lock_window + l.applied (and in Resilience::cooling, retain entries within self.lock_window unless cleared by record_success), while keeping until > now only for the usability check.
Measurement proving it worked: Under steady repeated 429s/5xxs after cooldown expiry, ModelLock::failures climbs 2 -> 3 -> 4... and cooldown_ms doubles (3000 -> 6000 -> 12000... or 120000 -> 240000...) instead of resetting to 1 / flat 3000 ms (before-value: 99.84% flat 3000 ms, # SECTION MEASURED §3, [UNCONFIRMED], and 37.5% steady live 429s, # SECTION MEASURED §6, [LIVE]).
Classification: Bug fix — current behavior directly contradicts lock_model's doc comment (# SECTION LAW-ESCALATION: "keeps escalating instead of restarting at 1").
3. Wire is_cooling_for + is_usable into pick_filtered and move shared-target stacks off priority
Exact arm/function quoted (# SECTION ANALYSIS, strategy.rs; # SECTION LIVE-CONFIG §2):
pub fn pick(...) { route(strategy, session, MODEL_SCOPE, candidates, rr, lkgp, None) }
and large-stack / small-stack: strategy: priority
Minimum edit: Pass !resilience.is_cooling_for(c.provider.as_str(), model) && resilience.is_usable(c.provider.as_str()) into pick_filtered at the router call site, and switch small-stack / large-stack strategy: from priority to p2c (which reads live TargetLoads::in_flight + success/latency via p2c_score).
Measurement proving it worked: Zero dispatches to cooling/dead heads after initial lockout (before-value: 555 zero-round-trip kilocode head refusals in 30 min # SECTION MEASURED §4, [UNCONFIRMED]) and live 429 attempt share drops below 37.5% (# SECTION MEASURED §6, [LIVE]) as p2c shifts traffic off throttled targets.
Classification: Bug fix for wiring pick_filtered (# SECTION LAW-ESCALATION explicitly calls !is_usable beside is_cooling_for "the pre-dispatch seam" for pick_filtered), and Feature for replacing priority with p2c.
4. Scope provider-level quota and auth retirement by shared account/pool key (pool_id) and surface total key auth lockout
Exact arm/function quoted (# SECTION LAW-CHARGE, attempt.rs; # SECTION LAW-ESCALATION, resilience.rs):
Terminal::Provider if multi => {} and Fault::QuotaExhausted => { ... resilience.lock_model(provider, model, LockReason::QuotaExhausted, quota_cooldown()) }
Minimum edit: Add one optional pool_id: Option<Strng> field on provider config / Resilience (falling back to provider) so QuotaExhausted and retire_provider key on pool_id, linking experiential-labs, exp-systemone, and exp-decisions (# SECTION LIVE-CONFIG §5), and trigger retire_provider when ar-exec reports all api_keys auth-locked (401/403) rather than ignoring multi permanently.
Measurement proving it worked: Daily consumption across the three experiential-labs aliases stops exceeding the 1,000,000 tokens/day cap (before-value: 1,428,993 tokens on 2026-11-26 triggering ~20 h 429 chain_throttled, # SECTION LIVE-CONFIG §5), and dead multi-key providers (11/11 kilocode INVALID_TOKEN, # SECTION LIVE-CONFIG §4) transition to is_usable == false rather than accumulating 555 per-request rejections (# SECTION MEASURED §4, [UNCONFIRMED]).
Classification: Feature — the current provider:model table (# SECTION STATE) has no representation for cross-provider shared credentials or multi-key pool exhaustion.
5. Populate earliest_skipped on open-breaker skips and stop turning permanent 402 exhaustion into client 429 retry loops
Exact arm/function quoted (# SECTION LAW-LOOP, attempt.rs; # SECTION LAW-CLASSIFY, attempt.rs):
if !resilience.is_usable(provider.as_str()) { ... continue; }
and if status == PAYMENT_REQUIRED || (status == RATE_LIMITED && QUOTA_EXHAUSTED_SIGNALS.iter().any(|s| lower.contains(s))) { return Fault::QuotaExhausted; }
Minimum edit: Add one helper Resilience::breaker_remaining(&self, provider) -> Option<Duration> and record it into earliest_skipped / skipped_by inside the !resilience.is_usable skip arm; additionally, tag PAYMENT_REQUIRED (402) without retry_after as retryable = false (or Terminal::Provider when balance is $0.00) rather than forwarding retry = true (429) to clients.
Measurement proving it worked: 100% of all-skipped open-breaker responses include a non-zero Retry-After (before-value: earliest_skipped stays None on !is_usable, # SECTION LAW-LOOP), and unfunded 402 pools (cline $0.00/$-0.08, # SECTION LIVE-CONFIG §4) stop returning retryable 429 with ~20 h or 3 s retry hints.
Classification: Bug fix for earliest_skipped (contradicts # SECTION LAW-LOOP: "a bare 503 reads as 'gateway broken' and a client that retries immediately just re-walks the same cooling chain"), and Feature for splitting 402 billing failures out of retryable 429.
Single-Paragraph Analyses (7–9)
7. Redundancy
[from the pack — # SECTION LAW-MULTI, # SECTION LAW-ESCALATION, # SECTION LAW-CHARGE] Given that # SECTION LAW-MULTI calls resilience.mark_multi once at startup for provider.api_keys.len() > 1 and Resilience exposes no unmark/removal method (# SECTION LAW-ESCALATION), is_multi(provider) is invariant across a process's lifetime: a given provider can reach either Fault::Throttled if multi or the single-credential Fault::Throttled arm, never both. That split creates real duplication and divergence across LAW-CHARGE: (1) in Fault::QuotaExhausted, the if multi check is duplicated in both the if let Some(after) = retry_after branch and the fallback branch, and both Fault::QuotaExhausted if multi and Fault::Throttled if multi duplicate the exact same pattern of charging nothing to Resilience and returning (duration, true); (2) Fault::Throttled if multi computes retry_after.unwrap_or(DEFAULT_BASE_BACKOFF) without the .max(DEFAULT_BASE_BACKOFF) floor enforced by the !multi Fault::Throttled and Fault::QuotaExhausted arms, allowing Retry-After: 0 or 1 to bypass the 3 s floor only on multi providers; (3) Fault::Transient (5xx, 502, empty 2xx) does call lock_model on multi providers while Fault::Throttled if multi skips lock_model completely, meaning a multi provider gets model-locked on a 5xx but never on a 429; and (4) inside # SECTION LAW-ESCALATION, both lock_model and lock_model_exact open with an if reason == LockReason::Terminal guard that LAW-CHARGE never calls (since Fault::Terminal calls retire_model directly), while scopes.locks.retain(|_, l| l.until > now) renders lock_model_exact's comment about preserving failures for subsequent non-hinted refusals dead after lock expiry.
8. Integration gaps
[from the pack — # SECTION ANALYSIS, # SECTION LIVE-CONFIG §2–5, # SECTION LAW-LOOP, # SECTION MEASURED §6] Beyond cached_prefix_tokens (hit 0 / miss 16,457 over ~10.2 h in # SECTION MEASURED §6, [LIVE]) and the single-window quota signal named in # SECTION STATE, the strategies in # SECTION ANALYSIS expect per-candidate inputs that # SECTION LIVE-CONFIG and attempt_loop never supply: Weighted (by_weight) reads Candidate::weight, CostOptimized (by_price) reads per-target pricing, and ContextOptimized (by_context_window) reads per-candidate context sizes, yet # SECTION LIVE-CONFIG §2 supplies none of those on targets: or steps: (defining only combo-level context_length: 1048576 so minimax 262144 had to be manually deleted, plus objective and fallback_only_on_quota_exhaustion fields that neither Strategy nor attempt_loop reads). Similarly, by_headroom fails open by scoring any unmonitored provider 1.0 (first), which ranks zero-telemetry or broken providers like pgsgrove, cline ($0.00 balances), and kilocode ahead of monitored pools; Strategy::parse("auto") returns Strategy::Auto("auto") while Strategy::all() still reports Deferred("auto") and route() admits Strategy::Auto degrades to by_rank if simulate_route wasn't called upstream; LeastUsed increments TargetLoads::serve(winner) at pick time before attempt_loop even checks is_cooling_for, while pick passes skip = None (pick_filtered isn't wired); provider_settings.<id>.stream_start_timeout_secs (# SECTION ANALYSIS-FAILOVER D8) is per-provider even though TTFT varies wildly per model (glm-5.3 1.5–4 s vs. glm-5.3-flash 173–302 s); large-stack lists experiential-labs twice (deepseek-v4.1-flash at slot 1 and gpt-6-luna at slot 3) despite attempt_loop and by_distinct_provider claiming no provider is tried twice; and ar-exec's multi-key pool state (nvidia 7 keys, cline 6 keys, kilocode 11 keys) is completely invisible to Resilience::snapshot, LkgpPins, and TargetLoads.
9. The agentic-experience question
[from the pack — # SECTION LAW-CHARGE, # SECTION LAW-LOOP, # SECTION ANALYSIS-FAILOVER D8–D10, # SECTION LIVE-CONFIG §4–5] A human watching a spinner tolerates 110–120 s of pre-commit silence (D8), an opaque final 404 or 502 (B7/D9), or a ~20 h 429 chain_throttled message (# SECTION LIVE-CONFIG §5), because the human stops or switches tools; an automated agent retries programmatically and pays wall-clock, turn budget, and context cost for every bad signal. Currently, aroute sends: (a) on multi 429s without Retry-After (99.84% in # SECTION MEASURED §3, [UNCONFIRMED]), 429 with an unjittered synthetic 3 s backoff (DEFAULT_BASE_BACKOFF) even though Fault::Throttled if multi cooled nothing, guaranteeing the agent's retry at t+3 s hits the same hot pool; (b) on single-cred 402 or daily quota (# SECTION LIVE-CONFIG §4–5), 429 with a ~20 h cooldown (Retry-After until UTC midnight) because classify_fault folds permanent 402 billing failures into retry: true; (c) on all-breaker skips (# SECTION LAW-LOOP), a bare 503 with earliest_skipped = None (no Retry-After) that triggers an immediate blind retry storm; and (d) on last-hop failures (D9), the raw final hop's status (e.g., 404) rather than a chain-level verdict. Under RFC 9110 §10.2.3 / §15.6.4 and RFC 6585 §4 (read 2026-11-29 at https://vertexaisearch.cloud.google.com/grounding-api-redirect/AUZIYQH_8y1Y7dR6V0eF5tN9kH2sX_3wM4gL1aC7zB8pP0uE6jR_5vW3oQ9yD2mT4hK_1nZ8rI6fA3sG0xU5bV7cY9eP=), paired with IETF RateLimit / RateLimit-Policy headers (draft-ietf-httpapi-ratel

## SECTION 2: the markdown read (may be truncated by the read tool)

ExplorePlaygroundHistoryBuildNew appMy appsGalleryManageDashboardDocumentation

# Audit of Aroute Routing Defects

150,285  tokens

 Model 7:16 PM Thoughts 

Expand to view model thoughts

### Preliminary Audit of Pack Claims & Internal Contradictions

Before answering Questions 1–9, auditing the pack's own claims against its code and arithmetic surfaces four load-bearing discrepancies:

1. **# SECTION MEASURED §6 ([LIVE], MEASURED-2026-11-29.md, 40 s sample on host racknerd, pid 2749547, population: axe-smoke-warmer sweep + operator probes) miscomputes its per-minute rates by a factor of 9.**

  - [from the pack — # SECTION MEASURED §6] From t0 to t0+40 s, ar_http_throttled_total increases by 3 (18,126 -> 18,129), ar_http_requests_total by 12 (35,431 -> 35,443), and ar_upstream_attempts_total by 8 (50,826 -> 50,834), giving 0.075/s (270/h), 0.30/s, and 0.20/s respectively.
  - [my own inference] Multiplying those exact /s rates by 60 yields **4.50 throttles/min** (matching 270/h / 60), **18.00 requests/min**, and **12.00 upstream attempts/min** — not the table's printed 0.50/min, 2.00/min, and 1.33/min (which mistakenly divided the 40 s deltas by 6). Consequently, the recorded storm (2,256 / 30 min = 75.2/min, [UNCONFIRMED]) vs. live rate (4.50/min, [LIVE]) is a **16.7x difference**, not 150x. The live **37.5% 429 ratio** (3 throttles / 8 upstream attempts in 40 s) and **uncontended lane** (waiting 0, shedding 0 over ~10.2 h cumulative 16,457 requests, [LIVE]) still stand.
1. **The recorded 30-minute block (# SECTION MEASURED §1–5, [UNCONFIRMED]) has no journal basis and contains internal count mismatches.**

  - [from the pack — # SECTION MEASURED, intro & §1–3] There is no production journal (journalctl -u aroute returns -- No entries --; stdout/stderr point to a pty socket). In §1, 1,289 + 966 = 2,255, yet the table prints total = 2,256. In §3, the "Same block and host" counts 2,422 + 4 = 2,426 429 lines — 170–171 more than §1. In §2, 1,624 attempt=1 lines and 1,112 attempt=2 lines average (1,624 + 1,112) / 1,624 = 1.68 dispatches per dispatched request (or 1.26 including the 555 zero-attempt refusals in §4), not 2.0.
1. **The operator's hypothesis is refuted by LAW-CHARGE and LAW-MULTI.**

  - [from the pack — # SECTION LAW-CHARGE, # SECTION LAW-MULTI, # SECTION LIVE-CONFIG §1 & §3] nvidia (7 keys) and cline (6 keys) run with multi == true, so 429s on nvidia/stepfun-ai/step-5-preview and cline/baidu/ernie-5.5-flash-preview:free do **not** charge at the model scope — Fault::Throttled if multi charges **nothing** to Resilience. Even when lock_model is called (!multi), all combos sharing a target share **one** provider:model key (# SECTION LIVE-CONFIG §3), which concentrates failures rather than fragmenting them.
1. **Pack comments contradict pack code on three structural invariants.**

  - [from the pack — # SECTION LAW-ESCALATION] lock_model's doc comment promises a model failing right after lockout expiry "keeps escalating instead of restarting at 1", while scopes.locks.retain(|_, l| l.until > now) deletes the entry before previous is read.
  - [from the pack — # SECTION STATE, # SECTION ANALYSIS vs. # SECTION LIVE-CONFIG §1 & # SECTION LAW-MULTI] STATE and ANALYSIS (ExpiryFirst) state "this build is one credential per provider" and "the account half of that key does not exist here", while LIVE-CONFIG §1 and LAW-MULTI declare multi-key pools of 7 (nvidia), 6 (cline), and 11 (kilocode), and LIVE-CONFIG §5 documents 1 key shared across 3 providers (experiential-labs, exp-systemone, exp-decisions).
  - [from the pack — # SECTION LAW-CHARGE vs. # SECTION LIVE-CONFIG §2] attempt_loop docs claim "no provider is tried twice", yet large-stack puts experiential-labs/deepseek-v4.1-flash at slot 1 and experiential-labs/gpt-6-luna at slot 3 and expects failover between them.

---

### Pack-Only Questions (1–3)

#### 1. Scope

- **Exact arm and location:** [from the pack — # SECTION LAW-CHARGE, FILE: crates/ar-route/src/attempt.rs (lines 753,1408); # SECTION LAW, FILE: crates/ar-route/src/resilience.rs (lines 35,62)] Per-line numbers inside excerpts are not printed; inside fn charge_failure, the exact line is:
Fault::Throttled if multi => (retry_after.unwrap_or(DEFAULT_BASE_BACKOFF), true),
where pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(3);.
- **Trace for the next request to the same provider:model:**

  - [from the pack — # SECTION LAW-MULTI, app.rs (lines 446,457); # SECTION LIVE-CONFIG §1] nvidia (7 keys) and cline (6 keys) have api_keys.len() > 1, so resilience.mark_multi(provider) sets multi == true (nvidia and cline carrying 1,289 and 966 429s in the unverified 30-min block, # SECTION MEASURED §1). (Note: exact YAML keys:-to-api_keys deserialization code is [not in evidence], though LIVE-CONFIG §1, §3, and VOCAB corroborate multi == true.)
  - [from the pack — # SECTION LAW-CHARGE & # SECTION LAW-LOOP, attempt.rs (lines 753,1408)] F

**NOTE: the markdown read above is TRUNCATED** (it returned 4944 chars, at the read tool's ~5 kB cap). Section 1 is the complete extraction and is the one to re-read.