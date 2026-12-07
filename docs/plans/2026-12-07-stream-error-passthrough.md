# Streamed upstream errors reach the client verbatim: plan

**Status: planned 2026-12-07; no code changed.**
Measured while investigating the operator-reported 2026-12-07 incident:
a client saw the upstream's own error text —
`failed to generate stream from OpenRouter: failed to invoke model
'baidu/ernie-5.5-flash-preview:free' with streaming: request failed with
status 404 {"error":{"message":"This model is unavailable for free…"}}` —
instead of the chain failing over. Journal evidence shows the non-streamed
path failing over correctly (nvidia 503/502 → kilocode 404 → cline 500/429
→ inkling 200 on both hosts), so the leak is a *streaming-specific* gap.

## What is already true (do not re-litigate)

- Non-2xx upstream statuses always classify `Failover` and the B2 ruling
  (v0.1.39) maps chain exhaustion to service-level 503/429 — verified live
  on both stream and non-stream requests (`503 all providers failed`).
- `error_status_in_body` / `error_status_in_sse` (`attempt.rs:631/669`)
  already detect a 2xx whose body is an error object — but only for
  **non-streaming** attempts, which are drained before classification
  (`attempt.rs:1589-1599`).
- `gate_first_byte` (`attempt.rs:1640-1658`) commits a streamed 2xx once
  any byte crosses within `first_byte_window` — byte-*presence* only.
- AR-8 heal exists in two places: `resumed()`/`SentText`
  (`routes.rs:2876-2939`) re-asks the chain when a stream closes having
  delivered no usable answer, and the deferred path (`routes.rs:1188-1232`)
  re-asks when zero chunks crossed.
- Credential rollback (401/402/403/429 + capacity 5xx/402 arms, v0.1.40)
  and `max_attempts` are live on both routers.

## The gaps

### G1 — a streamed 200-with-error-body is never classified (primary)

`attempt_sweep` only populates `scan` for classification from a *drained*
non-streaming body. For `stream: true`, `drained` is `String::new()` and
`body_text(&upstream)` reads `upstream.error_body`, which only ever holds
**non-2xx** bodies (`attempt.rs:1583-1604`, comment at 531-535 says it
outright: "the streaming relay never does — its frames cross untouched").

So an upstream that answers a stream request with **HTTP 200 +
`{"error":{…}}`** — a shape OpenRouter-backed providers (kilocode, cline)
are known to emit — classifies `Success`, passes `gate_first_byte` on the
error bytes themselves, and the relay ships the upstream's error verbatim
to the client. The client sees HTTP 200 + an error payload: "interrupted
streaming", exactly the reported symptom. The classifier machinery to catch
this already exists; the streaming path simply never feeds it bytes.

### G2 — the AR-8 heal relays error bytes before it judges them

`resumed()` (`routes.rs:2883-2888`) yields every chunk to the client *as it
arrives* and only evaluates `sent.delivered_no_answer()` after the stream
closes. An upstream SSE `data: {"error":{…}}` frame therefore crosses to
the client **before** the heal can fire — and most client SDKs abort on the
first error event, so the splice never becomes visible. `SentText::feed`
(`routes.rs:2631`) also does not recognise error frames at all: they set
neither `content` nor `finished`, so a stream of *only* error frames counts
as "no answer" (heal fires, too late) rather than as a failure.

The deferred path is worse: `routes.rs:1199-1203` counts **raw chunks** —
one upstream error frame is `delivered = 1`, so the re-ask never fires at
all.

### G3 — the heal re-ask bypasses the sweep

Both heal sites dispatch siblings directly:
`routes.rs:2907-2924` iterates `plan.targets` calling
`exec.post_chat` per target, checking only `upstream.status.is_success()`.
No credential rotation (`usable_credentials`/`pick_key` cooldowns are
bypassed — a dead key is re-hit), no `note_key_result` strikes, no
resilience breaker accounting, no `first_byte_window` gate on the sibling.
A heal that re-asks a cooled provider can spend the client's remaining
deadline on a target the sweep already convicted.

### G4 — no observability for the error-shaped-200 class

Nothing logs or counts "upstream answered 200 with an error body/frames".
The incident was diagnosable only by reading journal WARN lines for
`status=404` failovers and reasoning about which path could relay a body.
A `classifier_rule` (e.g. `success_body_error_stream`) plus a WARN with
provider/model would make the next occurrence a one-line journal query.

## Work items

### ROUTE-16 — classify streamed error-shaped 2xx before commit (G1+G4)

Extend the first-byte gate into a **first-frame verdict**: buffer the
stream's leading bytes (bounded, ~4 KB or until the first `data:` payload
parses) and run the existing `error_status_in_body`/`error_status_in_sse`
scan on them *before* `Step::Success` commits. Error-shaped → `Failover`
with the body's status and `classifier_rule = "success_body_error_stream"`
+ WARN log. Content-shaped or window expiry → commit as today. The buffered
bytes are replayed into the relay so nothing is lost. Non-streaming path
unchanged (already drained+scanned).

Constraint: the scan must not delay TTFT-sensitive lanes beyond
`first_byte_window` — it shares the same window, so worst case is the
window already paid.

### ROUTE-17 — withhold upstream error frames until the heal verdict (G2)

In `resumed()`/`SentText`: recognise `{"error": …}` frames (OpenAI SSE
shape; extend to Anthropic/Responses dialects the relay already parses).
Buffer the *first* error frame instead of yielding it; if the stream then
closes with no usable answer, drop the buffered error frame and splice the
sibling's stream (the existing heal). If real content preceded the error,
release the buffered frame and let it ride — a mid-answer upstream error is
information, not a failover signal. Apply the same "error frame ≠
delivered chunk" rule to the deferred path's `delivered` counter.

### ROUTE-18 — route heals through the sweep, not raw `post_chat` (G3)

Replace the per-target `exec.post_chat` loops in `resumed()` and the
deferred re-ask with a bounded `attempt_loop` over the remaining targets
(same canonical request, remaining deadline, same resilience config), so
credential rotation, key strikes, breaker accounting and the first-byte
gate all apply to heal attempts. Fall back to the current direct dispatch
only if the sweep cannot be expressed without restructuring `resumed()`'s
stream-splice signature — decide at implementation time, record the choice.

## Verification

- Unit: `Scripted`/`Pooled` doubles returning 200 + `{"error":{…}}` for
  `stream: true` must produce `Failover`, not `Succeeded` (G1);
  SSE error-frame-only streams must trigger the heal without the error
  frame reaching the yielded chunks (G2); heal attempts must tick
  `note_key_result`/breaker state (G3).
- Live: a stub or a cooled-target probe through `fast-quality` with
  `stream: true` must return sibling content, never upstream error text.
- Regression: `cargo test --workspace --locked` + clippy `-D warnings`;
  existing AR-8 tests (`sent_text_*`, truncated-stream cases) must still
  pass — the change narrows what counts as "delivered", it does not remove
  the heal.

## Open question for the operator

The reported 404 body names OpenRouter internals. Two candidate sources:
(a) a streamed 200+error-body through aroute (G1 — this plan), or (b) a
client bypassing aroute entirely (kilocode/cline CLI pointed at
OpenRouter directly). The plan fixes (a) regardless; confirming which
client/model id produced the error closes the loop. If it was (b), the fix
is harness config, not router code.
