# LIVE CONFIG EXTRACT — racknerd production, 2026-11-29

Source: /home/nerd/.config/ar/config.yaml on racknerd (107.173.144.77), the config the
running aroute pid 2749547 loaded. Extracted verbatim except that every `keys:` entry is an
env reference ($AR_KEY_*) and none is a literal, so the credentials block needs no redaction.
Only the sections this review needs are copied: the routing combos in play and the provider
key counts for the four providers the MEASURED section names.

## 1. Key counts (the credential posture) — counted from the providers block

| provider | credentials declared | posture |
|---|---|---|
| `nvidia` | 7 (`key: nvidia` + `nvidia-2`..`nvidia-7`) | multi-credential |
| `cline` | 6 (`key: cline` + `cline-2`..`cline-6`) | multi-credential |
| `kilocode` | 11 (`key: kilocode` + `kilocode-2`..`kilocode-11`) | multi-credential |
| `experiential-labs` | 1 — `key:` only, no `keys:` list (custom_provider, openai-compatible) | single-credential |
| `pgsgrove` | 1 — `key_ref:` only, no keys list (custom_provider) | single-credential |

Counted from the live config. `kilocode`'s 11 matches the refusal string in MEASURED §4
exactly, and `nvidia`'s 7 matches the live config's own comment "every one of the 7 nvidia
keys", so the counting method agrees with two independent statements in the pack.

## large-stack

```yaml
- id: large-stack
  strategy: priority
  objective: quality
  # The pinned head was nvidia/moonshotai/kimi-k3.1-pro. It stopped producing
  # headers on 2026-11-25 and by 2026-11-26 every one of the 7 nvidia keys
  # returned zero bytes on a 200s direct probe, so aroute burned the full 120s
  # per-attempt budget on it before failing over: 1094 hangs in 24h, each one a
  # ~120s stall for the client. Measured through the router on 2026-11-26:
  # large-stack answered in 3.6s when kimi's slot was skipped, and 123.1s /
  # 122.0s on the two runs that paid the hang.
  # 2026-11-26: or-agentic, or-decisions, and the built-in openrouter entry were
  # REMOVED. They were three configs of one upstream and one key pool, and
  # or-agentic is an OpenRouter pass-through: per operator rule 0d only free
  # slugs work there and kimi-k3.1-pro must come from nvidia, not from or. The
  # nvidia route to kimi hangs (>200s, zero bytes), measured 2026-11-26 on a
  # 200s and a 300s probe with laguna as a control answering in 1.8s. So
  # kimi-k3.1-pro is simply absent from this stack until the nvidia route is
  # fixed, and the lane is ordered quality-first per AA Index.
  # max_ttft_ms was 120000, which is what let the hang hide inside the lane's
  # own budget instead of failing over fast. The head now answers in ~2.3s, so
  # 10s fails over to gpt-6-luna (1.4s) rather than stalling the request.
  # AR-3: five targets, so the global cap of three is raised -- without the
  # raise targets four and five are unreachable, which is the defect this
  # field exists to remove. Six on 2026-11-27, back to five when minimax
  # (262144 context) was removed under the lane's 1M rule.
  max_attempts: 5
  # experiential-labs/gpt-6-luna is NOT at the head of this lane: the
  # experiential-labs key is ONE credential shared by experiential-labs,
  # exp-systemone and exp-decisions, and it draws on a 1M tokens/day free
  # pool. This lane consumed 1,428,993 tokens on 2026-11-26, so aroute
  # reserves the daily budget and answers 429 chain_throttled with a ~20h
  # cooldown even though the upstream itself still answers 200 (verified
  # from both hosts). A budget-limited target must never lead a lane and
  # must never be the only route, or one exhausted day takes the whole lane
  # down. It stays in the chain, demoted behind targets on independent
  # pools.
  targets:
  - experiential-labs/deepseek-v4.1-flash
  - pgsgrove/deepseek-v4.1-flash-1017
  - experiential-labs/gpt-6-luna
  - nvidia/stepfun-ai/step-5-preview
  - cline/baidu/ernie-5.5-flash-preview:free
  steps:
  - target: experiential-labs/deepseek-v4.1-flash
    fallback_only_on_quota_exhaustion: false
    id: deepseek-v4.1-flash
  - target: pgsgrove/deepseek-v4.1-flash-1017
    fallback_only_on_quota_exhaustion: false
    id: deepseek-v4.1-flash-1017
  - target: experiential-labs/gpt-6-luna
    fallback_only_on_quota_exhaustion: false
    id: gpt-6-luna
  - target: nvidia/stepfun-ai/step-5-preview
    fallback_only_on_quota_exhaustion: false
    id: step-5-preview
  - target: cline/baidu/ernie-5.5-flash-preview:free
    fallback_only_on_quota_exhaustion: false
    id: ernie-5.5-flash-preview
  context_length: 1048576
```

## small-stack

```yaml
- id: small-stack
  strategy: priority
  objective: speed
  targets:
  - kilocode/nvidia/nemotron-3.5-super-vl:free
  - nvidia/stepfun-ai/step-5-preview
  - experiential-labs/gpt-6-luna
  steps:
  - target: kilocode/nvidia/nemotron-3.5-super-vl:free
    fallback_only_on_quota_exhaustion: false
    id: nemotron-3.5-super-vl
  - target: nvidia/stepfun-ai/step-5-preview
    fallback_only_on_quota_exhaustion: false
    id: step-5-preview
  - target: experiential-labs/gpt-6-luna
    fallback_only_on_quota_exhaustion: false
    id: gpt-6-luna
  context_length: 1048576
```

## 3. Fragmentation: how many combos route to each target

Computed from the live config. A target that several combos route to shares **one**
`provider:model` key in the throttle table, whether or not those combos are distinct, and
regardless of which slot the target occupies in each.

| target | combos routing to it |
|---|---|
| `experiential-labs/gpt-6-luna` | **4** — `large-stack` (3), `small-stack` (3), `fast-quality` (2), `gpt-6-luna` (1) |
| `nvidia/stepfun-ai/step-5-preview` | **4** — `large-stack` (4), `small-stack` (2), `fast-quality` (3), `step-5-preview` (1) |
| `experiential-labs/deepseek-v4.1-flash` | **3** — `large-stack` (1), `fast-quality` (4), `deepseek-v4.1-flash` (1) |
| `kilocode/nvidia/nemotron-3.5-super-vl:free` | **3** — `small-stack` (1), `beam-free` (1), `nemotron-3.5-super-vl` (1) |
| `pgsgrove/deepseek-v4.1-flash-1017` | **2** — `large-stack` (2), `pgsgrove/deepseek-v4.1-flash-1017` (1) |
| `cline/baidu/ernie-5.5-flash-preview:free` | **2** — `large-stack` (5), `fast-quality` (5) |
| `exp-systemone/jev-latest`, `clef`, `clef-flash` | **2** each — own combo plus `decision-pool` |
| remaining 7 targets | **1** each — single-combo |

`nvidia/stepfun-ai/step-5-preview` is the target that carried 1,289 of the 2,256 recorded
throttles. It is routed to by four distinct combos, on a provider holding 7 credentials, all
under one `provider:model` key. The single-credential providers — `experiential-labs` and
`pgsgrove` — each have exactly one credential, so they take the *other* `charge_failure`
arm from nvidia's siblings even when both are throttled by the same upstream event.

The credential the config comments warn about is the reverse case: `experiential-labs` is
one credential serving three providers (itself, exp-systemone, exp-decisions) on a shared
1M-token/day pool. One `provider:model` key cannot express that sharing.

## 4. Dead-combo register, verbatim from the live config's own comments (2026-11-29)

The live config documents its own dead spots; these are quoted, not inferred:

- `beam-free` — "This combo is therefore single-target on a dead provider: it returns
  402/upstream_unavailable and has nothing to fail over to." Left in place: §0.
- `nemotron-3.5-super-vl` — "BOTH targets are dead" — kilocode 401 INVALID_TOKEN on all
  11 `AR_KEY_KILOCODE*`, cline 402 insufficient_credits with measured balances $0.00,
  $-0.08, $0.01, $0.01, $0.01, $0.01.

These corroborate the MEASURED §4 figure from the other side: the config itself says all
11 kilocode credentials are dead, which is why every request routed to a kilocode head
was refused without a round trip.

## 5. The credential-shared-pool note, verbatim

From `large-stack`: "experiential-labs/gpt-6-luna is NOT at the head of this lane: the
experiential-labs key is ONE credential shared by experiential-labs, exp-systemone and
exp-decisions, and it draws on a 1M tokens/day free pool. This lane consumed 1,428,993
tokens on 2026-11-26, so aroute reserves the daily budget and answers 429 chain_throttled
with a ~20h cooldown even though the upstream itself still answers 200."

That is the operator's own record of a **token-pool** rate limit — a limit whose unit is
neither model nor credential — being enforced by a router that scopes its table by
provider and model. It is pack evidence that the charging granularity and the limit's
granularity can disagree.
