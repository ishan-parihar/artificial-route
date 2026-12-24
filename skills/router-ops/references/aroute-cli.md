# aroute's own surface — every verb, what it owns, how it bites

`aroute` is the owner of the router's state. The scripts and skills around it
are guards and bench tools that the CLI does not yet absorb; anything they
say about a config block is derived from the CLI, not a second source of truth.

Every verb takes `-c, --config <PATH>` (default `./config.yaml`, **relative to
the working directory**) and `--system` for the systemd scope. Always pass
`-c "$AR_CONFIG_PATH"` from a checkout: the repository ships a fixture
`config.yaml`, and reading it silently reports or writes the wrong fleet.

## Read only — safe anywhere, the first thing to run

| Verb | Answers |
|---|---|
| `aroute doctor [--json]` | config parses, credentials resolve, registry is consistent; exit 1 names the fault |
| `aroute configure` | the effective config *after* env resolution — the only honest view of a `key_ref:` |
| `aroute models` | every routable id: combo targets plus registry-declared models |
| `aroute providers` | configured providers and the credential each dispatches under |
| `aroute combo list` | combos and their distinct provider sets |
| `aroute rankings show [--min-score N] [--json]` | the cached Artificial Analysis v2 snapshot — dated, versioned, offline |
| `aroute rankings compare <model...> [--json]` | side-by-side index/pricing/perf for named models |
| `aroute cost-report [--key K] [--limit N] [--json]` | spend and tokens since the ledger reset |
| `aroute service status` | units running *and* answering — not just `systemctl is-active` |
| `aroute harness list\|check` | every harness list against the router's own combos |
| `aroute keys list` | what the credential store holds, and what it cannot |
| `aroute skill list\|print\|install` | the embedded `router-ops` skill payload |

## Rankings — the quality signal

`aroute rankings` wraps the Artificial Analysis v2 API
(<https://artificialanalysis.ai/data-api/docs>, free tier 100 req/24h):

- `refresh [--api-key-env VAR] [--cache PATH] [--allow-version-change] [--json]`
  — fetches `/api/v2/language/models/free` into
  `${AR_STATE_DIR:-~/.local/state/ar}/aa-rankings.json`. Refuses to overwrite a
  cache whose `intelligence_index_version` differs unless
  `--allow-version-change` is passed.
- `show` / `compare` read the cache only — no key, no network.

A missing or stale cache is a finding to report, not a reason to invent
scores.

## Config blocks — each verb owns exactly one section

Every one of these is a **YAML write**: it rewrites one section in place, so
back the file up, run `aroute doctor` afterwards, and never run two of them
concurrently on the same file.

| Verb | Section it owns | Notes |
|---|---|---|
| `aroute combo add\|remove\|target` | `combos:` | `add` validates first; `remove` refuses while another combo steps or judges through it; `target` is the surgical edit. A lane needs `--context-length` or no harness can list it. |
| `aroute visibility show\|block\|unblock\|hide-paid\|allow\|deny` | `catalog_visibility:` | A `deny` wins an overlapping `allow`. |
| `aroute provider-settings show\|exclude\|include` | `provider_settings:` | per-provider `excluded_models` globs |
| `aroute continue-on-cut show\|add\|remove` | `continue_on_cut:` | which providers may take over a cut streamed reply |
| `aroute oauth list\|add\|remove` | `oauth:` | prints credential *names*, never values |
| `aroute limits set\|clear` | `limits:` | per-key rpm and spend; `clear --key` or the whole block |
| `aroute harness apply` | harness model lists | opencode/jcode/pi/omo written, dsh merged, codex via `aroute codex` |
| `aroute codex` | `~/.codex/aroute-models.json` | refuses an existing catalog without `--force` |

## Run the router

| Verb | Use |
|---|---|
| `aroute serve` | the listener, foreground (systemd runs this) |
| `aroute run` | one completion through the real router, printed — the smallest end-to-end check |
| `aroute dashboard` | the bundled web UI |
| `aroute service status\|start\|stop\|restart\|enable\|disable` | the units; `upgrade` owns binary replacement, not `service` |
| `aroute mcp [--list] [--http ADDR]` | the MCP control plane; `--http` refuses a non-loopback address |
| `aroute token` | prints the router's API key on stdout — never paste it into a file or a commit |

## Gate and credentials

| Verb | Use |
|---|---|
| `aroute keys arm-gate` | generates the 32-byte master into the credential store and mints the first client token |
| `aroute keys mint\|revoke` | further tokens, and immediate revocation |
| `aroute auth login\|logout\|status` | browser-session OAuth providers; `status` says why a session is not armed |

`scripts/gate-token.sh` (in this repo) re-mints the **gate JWT** into its
harness consumers after a rotation — a different credential from a `keys`
client token. Its consumer list is private: it reads
`${AR_OPS_OVERLAY:-~/.config/ar/ops-overlay}/consumers.env`.

`AR_MASTER_KEY` / `AR_HTTP_MASTER_KEY` live in the operator env file, which
is **append-only over ssh**: copying a local copy that lacks the master keys
to a remote host breaks the credential store and every issued token.

## Destructive or state-importing — read the reference first

| Verb | Why it needs care |
|---|---|
| `aroute sync` | rewrites `combos:` and `custom_providers:` from the dashboard's DB and destroys the lane table. **Never bare**: guard it first. Use `--dry-run` to see the diff. |
| `aroute import --from omniroute\|litellm` | additive provider/model import into `config.yaml` + `registry.json`; review the diff, it does not prune |
| `aroute upgrade` | fetches a release and replaces the executable; restart the service afterwards and re-check `aroute doctor` |
| `aroute server` | moves the listen address — a move the dashboard and every client's baseURL must follow |

## Where a verb is missing

If a management action has no verb, the fix belongs in `crates/ar-cli`, not
in a new script: the vendored scripts exist because the CLI had not absorbed
them yet, and every one of them is a place the docs can go stale.
