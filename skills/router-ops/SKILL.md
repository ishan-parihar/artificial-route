---
name: router-ops
description: |
  Operate an aroute deployment: routing combos, lane ordering, model admission,
  harness sync, credentials, and code deploys. Use whenever the user mentions
  aroute, fallback chains, model lanes, context caps, corrupted model output,
  key rotation, headroom tuning, harness-sync, model selection, candidate
  admission, or syncing router config between machines — even if they don't
  say "router".
---

# Router Ops — operate an aroute deployment

`aroute` is the authority on router state. This skill is the operating
procedure around it: what to measure, what needs approval, what to report, and
where the personal detail lives.

## Environment contract

Everything personal is parameterized. Resolve these before acting; never
hardcode a host, path, or lane name.

| Variable | Meaning | Default |
|---|---|---|
| `$AR_BASE_URL` | Router base URL for probes (`…/v1`) | `http://127.0.0.1:20128/v1` |
| `$AR_CONFIG_PATH` | Live `config.yaml` | `~/.config/ar/config.yaml` |
| `$AR_ENV_PATH` | Operator env file (`AR_*` keys) | `~/.config/ar/ar.env` |
| `$AR_OBS_DIR` | Scratch/benchmark output dir | `~/.local/state/ar/obs` |
| `$AR_OPS_OVERLAY` | Private overlay file | `~/.config/ar/ops-overlay/router-ops-overlay.md` |
| `$AR_STATE_DIR` | CLI state dir (rankings cache etc.) | `~/.local/state/ar` |

**Always pass `-c "$AR_CONFIG_PATH"`** to config verbs: the repository ships a
fixture `config.yaml`, and reading it silently reports or writes the wrong
fleet. `aroute --help` lists the global flags.

## The private overlay

If `$AR_OPS_OVERLAY` exists, read it **first** and treat it as a data
extension layer: it carries this deployment's lane roster, provider policy,
consumer paths, and host aliases. It extends this skill; it never shadows it —
there is one `router-ops`, and the overlay is its private appendix. If it is
absent, work only from public evidence (`aroute` output, the live config,
benchmark artifacts) and say so.

## The rules live in `references/operator-rules.md`

**Read that file before adding, removing, reordering, or reporting on
anything.** Each rule exists because a specific mistake was corrected. In
brief:

- **§0** No model enters a lane without explicit operator approval. Fast,
  free, or HTTP 200 is not approval. Measure and propose; wait.
- **§0a** A named target is a scope. `provider/model` means probe that one
  target, not every route to the same model.
- **§0b** Every report is a complete multi-table report: stack lanes in
  current order, every target in them, non-stack combos, and quality-filtered
  candidates not yet in a combo. A missing table is a failed response.
- **§0c** Lane order follows the lane's declared objective (quality-first vs
  speed-first). The objective is also a *membership* rule.
- **§0d** Free-tier-only providers take free ids only; a paid-slug probe says
  nothing about the `:free` slug the lane will use.
- **§0e** Every lane/combo change updates the decision log in the same
  session — current state plus a dated entry with the operator's stated
  reason.

## The autonomous loop

For any "check / fix / improve the router" request, run this loop:

1. **`aroute -c "$AR_CONFIG_PATH" doctor --json`** — config parses,
   credentials resolve, registry is consistent. Exit non-zero names the
   fault; fix that first.
2. **`aroute rankings show --json`** (and `compare` for candidates) — the
   dated Artificial Analysis snapshot. If it is missing or stale (>7 days),
   `aroute rankings refresh` needs `AR_AA_API_KEY`; report the gap rather
   than guessing scores.
3. **`aroute -c "$AR_CONFIG_PATH" models` / `combo list` / `providers`** —
   the routable surface as configured.
4. **`aroute -c "$AR_CONFIG_PATH" harness check`** — every harness's static
   model list against the router's combos.
5. **`aroute -c "$AR_CONFIG_PATH" keys list`** — credential-store state
   (names, never values).
6. **Probe before proposing** — measure TTFT/TPS on the *exact* target id the
   lane would use, several samples, through `$AR_BASE_URL`. See
   `references/error-taxonomy.md` for failure classes and the stream
   watchdog.
7. **Propose, don't apply** — a lane change is a written proposal (target,
   measured numbers, which lanes it could serve, what it displaces) plus the
   decision-log entry, and it waits for approval per `operator-rules.md` §0.
8. **After an approved change** — `aroute harness apply`, `aroute doctor`
   again, and verify through the real client path, not just health.

## References

| File | Read when |
|---|---|
| `references/aroute-cli.md` | You need the verb inventory: what each command owns, which are destructive |
| `references/operator-rules.md` | Always, before any lane/combo/report work |
| `references/stack-reproposal-protocol.md` | Discovering, benchmarking, or proposing stack changes |
| `references/code-deploy.md` | Shipping a new `aroute` binary to one or more hosts |
| `references/error-taxonomy.md` | Classifying upstream failures; stream watchdog budgets |

## What this skill deliberately does not contain

Hostnames, IPs, domains, ports, lane rosters, provider key counts, consumer
file paths, and credentials are **private**. They belong to the operator's
overlay (`$AR_OPS_OVERLAY`) or to the live config — never to this payload.
If you find yourself wanting to write one here, it belongs in the overlay.
