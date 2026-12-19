# Phase 0 request and dispatch correlation

Date: 2026-12-19
Assessment: `~/.agents/skills/router-ops/runs/20261219-aroute-reactive-fallback/report.md`
Status: local implementation checkpoint only. Not deployed and not live-verified.

## Scope

This checkpoint implements payload-free request, attempt-chain, and dispatch correlation for the main chat path. It records:

- the HTTP trace ID, chain identity, target/pool roles, and exact provider/model;
- monotonic dispatch and chain timestamps;
- retry, credential-retry, field-downgrade, hedge, cancellation, and terminal outcomes;
- the dispatch that actually served a buffered or streamed response;
- opt-in usage correlation through nullable columns on the existing usage ledger;
- append-only chain, dispatch, and late-phase tables with migration coverage.

The new Prometheus counters expose request outcomes, actual dispatches, and successful fallback use. They do not export raw request IDs. Superseded same-target responses count as failures; abandoned and pending calls remain aborted rather than being counted as provider failures.

An end-to-end streamed test joins the HTTP `x-ar-trace-id` to usage and the serving dispatch. Route integration tests cover ordinary success, reactive failover, same-target retries, hedge winner/loser correlation, credential retries, direct continuation dispatch, and cancellation. Deferred tests cover real HTTP success correlation plus deterministic initial/re-ask chain separation and in-flight cancellation. Continuation tests cover whole-answer healing, direct prefill continuation, replacement-only usage, failed-candidate suppression, and client-drop behavior. Ledger tests cover migration, append-only behavior, late observations, unknown-parent refusal, legacy NULL correlation, and chain-ID lookup by trace.

## Deliberate boundaries

- No lane membership, lane order, timeout value, or timeout semantic was changed.
- Legacy attempt-loop entry points and legacy uncorrelated usage recording remain available.
- Telemetry persistence is best-effort. If chain persistence fails, usage correlation is not emitted with an unparented dispatch reference; the legacy uncorrelated accounting path remains in use.
- A speculative hedge dispatch records the actual serving dispatch. The older `AttemptOutcome` provider/model attribution is intentionally unchanged in this telemetry-only checkpoint. Correcting that attribution is a separate behavior change requiring review.
- Deferred replacement/re-ask chains and whole-answer/prefill healing create fresh telemetry and correlate final streamed usage to the actual replacement serving dispatch. One outer usage tee records the final client-visible stream once; uncommitted failed-heal candidates and dropped streams record no usage.
- The stream scanner is compiled but not connected to relay phase persistence. First-visible output, decode windows, visible/reasoning/tool token separation, and completed-stream P2C signals are not implemented.
- No reliability ranking is inferred from these tests or event counts. Production denominators require deployed data with coverage and unknown outcomes disclosed.

## Remaining work

1. Phase 1: explicit attempt/request reliability denominators and per-attempt P2C accounting.
2. Phase 2: one absolute original-request deadline and no transparent replay after output, behind separately approved opt-in policy.
3. Phase 3: relay stream-completion and decode telemetry.
4. Separate review of the pre-existing hedge `AttemptOutcome` attribution defect before changing routing behavior.
5. Deployment only with separate approval, byte-identical local/edge-node artifacts, guards, drift checks, live verification, rollback planning, and decision-log updates.
