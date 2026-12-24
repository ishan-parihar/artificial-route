# Client error taxonomy + stream watchdog

How agent harnesses should classify aroute failures and what to do about each
class. Pairs with the server-side `x-ar-error-class` header **and the
`error.class` field inside the standard OpenAI error body** and the
`cooldowns[]` body on 429s.

**Compatibility note:** harnesses interact with the OpenAI endpoint, so the
class is mirrored into `error.class` in the JSON body — every SDK error path
parses that envelope already. Read the class from the body; use the header
only if your client already surfaces response headers. Example 429 body:

```json
{"error": {"type": "rate_limit_error", "code": "rate_limited",
           "reason": "chain_throttled", "class": "throttled",
           "message": "every provider in the chain is throttled",
           "cooldowns": [{"target": "provider/model",
                          "retry_after_secs": 42}]}}
```

## The classes

| `error.class` (body) / `x-ar-error-class` (header) | HTTP | meaning | agent action |
|---|---|---|---|
| *(absent)* | 2xx | served | proceed; `x-ar-decision` names strategy/provider/model for forensics |
| `throttled` | 429 | every chain leg cooling; `cooldowns[]` + `Retry-After` say which and for how long | sleep `Retry-After` (or min of `cooldowns[].retry_after_secs`), retry the SAME combo. Do not fail over — the router already walked the whole chain |
| `quota_exhausted` | 402 | a provider allowance is spent; no retry interval helps | fail over to an alternate combo/lane immediately; alert if all lanes share the budget |
| `upstream_error` | 503/429/400 | providers refused or dropped after the chain exhausted | fail over client-side ONCE (different combo); if it repeats, mark the combo degraded for the session and escalate |
| `aborted` | varies | the router stopped the attempt itself (deadline, guard) | treat like `upstream_error` but log the `x-ar-attempt-diagnostic` header — it names the leg that died |
| `unavailable_permanent` | 503 | every leg in the chain is **retired**, not cooling — upstream killed the models | do NOT retry or wait: the lane is dead until config changes. Check `/v1/status` `combos[].legs` (`usable`/`cooling`/`retired`) and the journal |
| *(no header, client-side timeout)* | — | harness watchdog fired: no headers, no chunks, or total-generation ceiling | count against model health; fail over; after N repeats mark combo degraded |

Rules that prevent retry storms:

1. **Never retry an identical terminal call.** If the same
   (combo, payload-shape) failed with a non-`throttled` class, the second
   attempt must change something: different combo, different session, or
   abort the task.
2. **`throttled` is the ONLY retry-same class**, and only after
   `Retry-After`. Everything else fails over or aborts.
3. **A hang is a failure, not a wait.** Streams that produce bytes but
   never terminate need the watchdog below — idle timeouts alone never fire
   on them.

## Stream watchdog (harness-side)

Server-side stream duration caps bound the worst case, but agentic calls
should abort far earlier. Recommended per-call budget:

- **total-generation ceiling:** ~180s for agentic chat calls (scale to the
  lane's observed p99; the ceiling catches runaway generation with margin)
- **TTFT ceiling:** the combo's `max_ttft_ms` + 15s (read it from
  `/v1/models` or config). Note any server-side first-byte hang cap: a
  `max_ttft_ms` override can raise the *stream* budget but first-byte
  patience may be clamped lower — dead-by-hang legs then cost the clamp,
  not the configured budget
- **repeated-chunk abort:** if the last N chunks are byte-identical
  (keepalive padding or a degenerate loop), abort — a model repeating one
  delta is not making progress

Python sketch (httpx-async):

```python
import asyncio, httpx, json, time

async def guarded_chat(client: httpx.AsyncClient, url: str, headers: dict,
                       payload: dict, *, total_ceiling=180.0, ttft_ceiling=75.0,
                       max_repeat=200) -> dict:
    t0 = time.monotonic()
    ttft = None
    last_chunk = None
    repeat = 0
    async with client.stream("POST", url, headers=headers, json=payload) as r:
        if r.status_code != 200:
            body = await r.aread()
            try:
                cls = json.loads(body)["error"].get("class", "http_error")
            except Exception:
                cls = "http_error"
            return {"ok": False, "class": cls, "status": r.status_code}
        async for line in r.aiter_lines():
            now = time.monotonic()
            if now - t0 > total_ceiling:
                return {"ok": False, "class": "watchdog_total"}
            if ttft is None:
                ttft = now - t0
                if ttft > ttft_ceiling:
                    return {"ok": False, "class": "watchdog_ttft"}
            if line == last_chunk:
                repeat += 1
                if repeat > max_repeat:
                    return {"ok": False, "class": "watchdog_repeat"}
            else:
                repeat = 0
            last_chunk = line
            yield line
```

Adapt the chunk test to the dialect (chat `delta.content` vs responses
`response.output_text.delta`); the budgets and the three abort classes are
the contract.
