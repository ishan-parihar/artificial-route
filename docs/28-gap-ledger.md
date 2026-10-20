# 28 — The gap ledger: every OPEN bug, decision and implementation gap, in one place

Status: **consolidated 2026-10-19.** Owner: this doc, for the *state* of every open item.
Companions: `TODO.md` (the register — the *work items*, which point here for detail),
[`docs/29-routing-quality.md`](29-routing-quality.md) (the **routing audit** and the
eleven fixes, with the live smoke evidence),
`docs/27-dashboard-contrast-and-upgrade-plan.md` (the `/ui` audit and contrast),
`docs/24-remaining-gaps-outline.md` (the **execution record** of the 2026-10-18 pass),
`docs/21-remaining-gaps.md` (the register that pass read), `docs/07-blockers.md` (provider
blockers), `docs/26-benchmarks-parity-gaps.md` (parity).

**Why this doc exists.** The open work was spread over five documents and the register, with
no row carrying a status that was re-verified against the tree. A reader asking "what is
actually still open?" had to reconcile `docs/21` (2026-10-17), `docs/24` (2026-10-18),
`docs/07`, `docs/26` and `TODO.md` by hand, and several of those rows had gone stale.
This doc is the **one answer to that question**: every row below was re-verified against
the working tree on 2026-10-19, and the row says how.

**Ownership rule (rule 1, one owner per question).** This doc owns *the state of an open
item*. `TODO.md` owns *the work item* — a register row per item, updated in place, with a
verdict appended. The two never restate each other: the register row says what to do and
points here; this doc says what is true and cites the evidence. A doc that used to own a
question (`docs/21`, `docs/24`) now owns the *history* of that pass, and points here.

**Status vocabulary** (the register's): `open`, `in-progress`, `done`, `rejected`,
`blocked`. A row that says `blocked` names **what** blocks it and **who** can unblock it.

---

## A. Security and access control (the ones that cost money)

| # | item | status | what is true now | unblock |
|---|---|---|---|---|
| **A1** | **The public `/ui` write endpoints are unauthenticated** | **fixed in code 2026-10-20 — STILL LIVE IN PRODUCTION** | The `/ui` router now carries **its own gate** (`crates/ar-cli/src/webui/auth.rs`), not the proxy's: an armed panel refuses every `/ui/api/*` call without a valid bearer token, and the write handlers refuse outright when the gate row cannot be decrypted. Verified in a real browser against an armed instance: unauthenticated → **401**, with a token → **200**, and the token can mint a client key. **Measured 2026-10-20 against the live endpoint, the hole is OPEN**: `POST https://aroute.redacted-user.com/ui/api/keys/mint` with no credential returned **200** and a signed `execute:completions` token, and that token answered `GET /v1/models` with **200** (without it, **401**). The running VPS binary is the **2026-10-19 20:44** build — the pre-fix one. The cloudflared ingress block (the `/ui` → 404 rule) is **in the config file but not in the running tunnel**: the file's mtime is `Oct 19 20:23` and the `cloudflared` process started `Oct 18 23:29`, and cloudflared reads its ingress rules at startup. `cloudflared tunnel ingress validate` reports **OK** and `ingress rule` matches the `/ui` block, so the file is correct and only the process is stale. | **Still the operator's, and ordered:** (1) `sudo systemctl restart cloudflared` on the VPS — this closes the hole **without** waiting for a release, and the config is already staged and validated; (2) then the release (version bump → tag → `release.yml` → VPS install) ships the gate itself, so the panel is reachable again but credentialed. **Never scp a locally built binary** (ledger C1). The four commits carrying this fix are also **unpushed**, so `git push` precedes the release. |
| **A2** | **Every token minted since 2026-10-19 20:07:58 is valid** | **open** | The exposure window opened when a parallel session re-armed the gate (the store file's mtime is 20:07:58; the row is now a readable `enc:v2` envelope). The audit's own probe tokens (`audit-probe`, `audit-verify`, `audit-verify-2`, `blast-radius-test`, `timing-probe-1..3`, `verify-home-store`, `verify-cfg-store`, `verify-cfg-store-2`) all carry `execute:completions` and are valid until the master changes. | Rotate the master and re-push to every consumer (`scripts/gate-token.sh push`). **This invalidates every harness token, so it is the operator's step.** |
| **A3** | **`aroute doctor` reports the gate as armed from the row's *name*, not from whether it decrypts** | **fixed 2026-10-20** | The doctor row now **decrypts** the gate row rather than reading its name (`crates/ar-cli/src/commands.rs`, `findings`). Three answers: no gate row → `skip` (the supported loopback-ungated install); a row that decrypts → `ok`; a row that **will not** decrypt → **`fail`**, with the text "the server is serving UNGATED". `fail` rather than `skip` because `doctor` exits 1 on a `fail` and that exit is the point: a broken gate is a broken install. |
| **A4** | **Two credential stores on the VPS, desynced** | open (partly resolved) | `AR_CRED_STORE` is **unset** in `~/.config/ar/ar.env`, and the unit has no `WorkingDirectory`, so `store_path` (`commands.rs:113-124`) resolves `credentials.db` **beside the config** for `serve` and **`./credentials.db`** for a shell whose CWD is `$HOME`. Two files, same `http-gate` row, different envelopes. **As of 20:2x both decrypt with the current master** (the parallel re-arm fixed the config-relative store) and `doctor` on the VPS reports `store,ok` and `gate,ok,armed`. The *trap* remains: one file is authoritative and the other is a stale copy that nothing points at. | The operator's ruling on which is canonical (ask **Q8**), then delete the other and set `AR_CRED_STORE` explicitly. |
| **A5** | **`loopback_only` refuses exactly what a browser sends from a public URL** | open | The rule refuses a request whose `Host` **or** `Origin` names a non-loopback authority (`crates/ar-server/src/app.rs:680-701`). The tunnel rewrites `Host` to loopback but forwards `Origin`, so a browser's cross-origin `fetch()` and its CSS-driven font requests are refused while a script's silence is admitted. Measured: the public `/ui/fonts/*.woff2` → **403** (both faces fail; `probe.mjs` 6 FAIL vs 0 FAIL on loopback); a browser `POST /ui/api/*` → **403**; `curl` → **200**. | Resolved for the *public* path by A1's ingress block. The general fix is A1's code change plus a decision on whether `loopback_only` should ignore `Origin` when `Host` is loopback. |
| **A6** | **The MCP HTTP transport has no bearer gate** | open | `aroute mcp --http <ADDR>` serves StreamableHTTP at `/mcp` behind the `mcp` feature, loopback only: `ar_mcp::serve_http` refuses a routable listener and rmcp's default `Host` allow-list is loopback. **The loopback bind and the scope guard are the only controls** — there is no credential check. | Same shape as A1, and the same law (RG-001): a route that changes state needs a credential. The MCP surface is stdio by default, so this is lower exposure. |
| **A7** | **A revoked token still authenticates** | open | `Tokens::introspect` verifies the signature and the expiry and **never consults the revoke list**; `Tokens::verify` is the one that checks it, and **neither `/v1`'s `AuthGate::verify` nor the new `/ui` gate calls it** (`crates/ar-server/src/keys.rs:253`, `crates/ar-cli/src/webui/auth.rs`). A token revoked with `aroute keys revoke` therefore keeps working until it expires. | The revoke list lives in the credential store, so consulting it means a second connection and a per-request lookup. It is worth doing for `/v1` and `/ui` **together**: a panel-only fix would leave `/v1` with the same hole and make the two surfaces disagree, which is worse than either being consistently incomplete. Not introduced by the panel work — the panel matched the server's existing behaviour. |
| **A8** | **The panel's gate resolves its state at boot, so a gate armed or broken *after* boot is not seen** | open | `GateState` is resolved once in `serve` and held in an `Arc` for the process's life (`crates/ar-cli/src/serve.rs`). Arming the gate with `aroute keys arm-gate` while the proxy is running does **not** turn the panel's gate on, and breaking the master does not turn it `Broken`. | A panel that stays unarmed for the life of the process is the safe direction (a gate that turns itself off is the dangerous one), so this is a **usability** gap rather than a security one. It is also the same shape as the boot-built routing the panel already tells the operator about (`pending_restart`). Making it live means re-resolving the gate per request, which costs a store read per request — the operator's call on whether the panel's freshness is worth that. |

---

## B. Decisions the operator owns (blocking code)

| # | item | status | what is true now | unblock |
|---|---|---|---|---|
| **B1** | **Should `/ui` be reachable from the internet at all?** | open | The blast radius of a mistake differs by two orders of magnitude between "SSH-forward only" (needs no code) and "publish it, gated" (needs a release and a token-in-the-browser flow). | Operator ruling, ask **Q7**. Register rows `UI-00`, `UI-01`. |
| **B2** | **The start cap, the model deadline and the failover status** | blocked | `STREAM_START_TIMEOUT_CAP` is 110s (`crates/ar-exec/src/lib.rs:155`); a second 110s start still runs past the 120s model deadline, so the two-stall case is not fixed. The model-aware JSON 504 already wins over the bare 504 (`c3bf93a`, `c7a841a`). The failover status is pinned by contract tests. | Operator ruling (docs/24 D1–D3). |
| **B3** | **May a routable bind be allowed while the bearer gate is armed?** | open | No shipped path reads `public`; `ServerConfig::from_env` is the only reader and it is test-only. The build stays loopback-only, and the three refusal texts now say what the build does. The in-code seam `TODO(#p1-config-public)` is text-corrected and waits on this. | Operator ruling (docs/24 G2). |
| **B4** | **`Limit.model` scopes *when* a row applies, not *what it counts*** | open | Unchanged; the choice is recorded in docs/23 G3 and the `--model` help text now says so. | Operator ruling (docs/24 C5). |
| **B5** | **Should the panel be able to restart the proxy after a write?** | open | Today the panel shows the restart command. `ConfigHandle::watch` exists in `ar-config` but is not attached (docs/16), so a restart needs that wiring or a systemd call. Neither is needed for correctness; both would make the panel much more useful. | Operator ruling, ask **Q9**. |

---

## C. Release, soak and operations

| # | item | status | what is true now | unblock |
|---|---|---|---|---|
| **C1** | **Commits after `v0.1.17` are unreleased** | open | Verified 2026-10-19: `Cargo.toml` is `0.1.17`, `v0.1.17` is the newest tag, and **14 commits** are unreleased on `main` (`bc622ef` … `196fb94`). The VPS runs the released `0.1.17` asset. | The operator's go — a version bump, an annotated tag, `release.yml`, then the VPS install. **Never scp a locally built glibc binary** (the 2026-10-19 incident). |
| **C2** | **The `failures` table only exists from the release that ships it** | open | `CREATE TABLE IF NOT EXISTS failures` (`crates/ar-tokens/src/ledger.rs:49`); older rows are not backfilled, so the failed-only view starts empty. | Ships with C1. Say it in the release notes. |
| **C3** | **No 12-hour soak against a released binary** | blocked (on C1) | `scripts/soak.sh` exists and has run four times — longest partial 51 samples, +996 KB, zero failures — but no 12-hour run has completed against a **released** binary. Two earlier attempts ended before acceptance (one operator-killed at 54 min, one host-wide SIGBUS at 1h52m), corrected in `5d7d8e8`. | Launch after C1, detached, killed by PID, CSV outside `/tmp`. |
| **C4** | **The registry snapshot lags OmniRoute's rotation** | open | `crates/ar-registry/src/providerMeta.json` is dated **2026-10-02** (17 days old at the time of writing), and `SNAPSHOT_TTL_DAYS` is 7. `doctor` warns past the TTL. `aroute import --from omniroute` regenerates it. A second scheduled sweep was **rejected** (docs/21 T8), so the cadence is an operations choice. | An operations decision: a weekly `aroute import`, or accept the warning. |
| **C5** | **`docs-check` does not gate** | open | `.git/hooks/pre-commit` runs `docs-check --staged --mode=warn` and does not gate. **Re-verified 2026-10-19: the orphan-page count is now 0** — the D003 orphans the 2026-10-18 pass counted (14) are gone, and the README rubric, the outward boundary, the per-package README contract and the genome boundary all pass. The only open question is whether to make it blocking. | Operator decision (docs/24 B6). |
| **C6** | **The cloudflared tunnel reload needs root** | open | The unit is a **root** system unit (`/etc/systemd/system/cloudflared.service`) reading a **user-owned** config. Editing the config needs no privilege; reloading it does: `kill -HUP` → `Operation not permitted`; `PUT http://127.0.0.1:20241/config` → 200 and a **no-op** (the runtime rules are unchanged). The only way is `sudo systemctl restart cloudflared`. Ingress rules are checkable without root: `cloudflared tunnel --config <file> ingress validate` and `... ingress rule <url>`. **Measured 2026-10-20 on the VPS:** the `/ui` → 404 rule **is in the config file** (mtime `Oct 19 20:23`), `ingress validate` says **OK**, and `ingress rule` matches the `/ui` block for `/ui/api/keys/mint` while still passing `/v1/models` through to the proxy — but the `cloudflared` process started `Oct 18 23:29`, **before** the edit, and cloudflared reads its ingress rules **at startup**. So the file is right and the running tunnel is running the old rules. | The operator's one command. A1 depends on it. |

---

## D. Code gaps in the proxy (not the panel)

| # | item | status | what is true now | unblock |
|---|---|---|---|---|
| **D1** | **Multi-provider `auto/*` pools fall back to config order** | **fixed 2026-10-19** | The `auto/*` **strategy** name resolved to `Deferred` → a 501, because `ar-config` parsed it as `Auto` and `ar-route` as `Deferred` and the server used the router's answer. `ar-route` now carries `Strategy::Auto(name)`, the eight variants resolve, and the server routes them through the virtual factory over the combo's **own** targets. The `auto/*` **model** name already worked. **Live:** a `strategy: auto/cheap` combo answers 200 (`x-ar-decision: strategy=auto/cheap`). | — |
| **D1b** | **Six of twenty-two strategies had no signal to rank on** | **fixed 2026-10-19** | `quota`, `in_flight`, `context_window`, `reliability` and `latency_inv` were never populated in production, so `headroom`, `reset-window`, `reset-aware`, `quota-weighted`, `quota-share-fair`, `expiry-first`, `context-optimized` and `cache-optimized` all degenerated to `priority`. The quota now comes from the store's `quota_snapshots` table, the context window from the registry, and the load table is written from the request's own outcome and latency. `cached_prefix_tokens` is still 0. | See `docs/29-routing-quality.md` §4 for what is still open. |
| **D1c** | **`lkgp`, `context-relay` and `cache-optimized` were unreachable on the request path** | **fixed 2026-10-19** | `ar-server`'s `order()` called `pick(strategy, None, …)` — a hardcoded `None` — so the session never reached the strategy. The LKG pin was written on every success and **never read**. **Live:** with one session key over a live and a dead target, the attempts went 2 → 1 → 2 (a different session), which is the pin being honoured and session-scoped. | — |
| **D1d** | **`strategy: pipeline` was wired to nothing** | **fixed 2026-10-19** | The server had no `Strategy::Pipeline` branch, so a pipeline combo went through the ordinary attempt loop where its stages became *fallbacks*. It is now a staged dispatch, and the stage answer reads the OpenAI shape as well as the Anthropic one. | — |
| **D1e** | **`random` was `round-robin` wearing a different name** | **fixed 2026-10-19** | Both used `fetch_add % len`. `random` is now a Fisher-Yates shuffle, as the reference's is. `fill-first` ≡ `priority` is **faithful** to the reference and is left alone. | — |
| **D1f** | **A client disconnect was charged to the provider** | **fixed 2026-10-19** | `ar-exec` had a typed `ExecError::Aborted`; the bridge flattened it into a string, so the loop cooled the key, locked the model and ticked the breaker for a cancelled request. | — |
| **D1g** | **A stale LKG pin was never cleared** | **fixed 2026-10-19** | `LkgpPins::clear` existed with no caller, so a pinned provider that failed stayed pinned for the whole 30-minute TTL. | — |
| **D1h** | **Unbounded body reads** | **fixed 2026-10-19** | The success body, the error body, the failure body, the judge body and the pipeline stage body are all capped **at the read**, not only at the slice. The 2 KB scan cap no longer silently scans the whole body when the cut lands mid-character. | — |
| **D2** | **Repeat detection of an empty/degenerate 200 is not implemented** | open | `docs/22-stream-and-failover-repair.md:73` says so. The streamed arm is the live gap: the first-byte gate sees bytes, not content, and a stream cannot fail over after it commits. The non-streamed arm is closed (one classified-empty failover per request, docs/22 D5). | It waits on a corpus that does not exist yet: the 2026-10-18 probe of `free-stack` returned **0 of 4** answers, all four 504 `upstream_timeout` after 150.0–150.1s. The open failure is the **stall** (B2), not the empty 200. |
| **D3** | **Inbound Responses `function_call` items, and the Ollama / cursor / clova / kiro renderers** | partly built | Tool declarations and `tool_choice` now cross every dialect that has them, and tool history crosses (an Anthropic `tool_use` or Gemini `functionCall` reads as a canonical `ToolCall`). **Landed 2026-10-19 (`22c6413`):** an Anthropic block that names no modality — `thinking`, `tool_addition`, `server_tool_use`, `container_upload`, `web_search_tool_result` — is now **dropped** instead of rejected with `unsupported content part type: not a routed modality` (a 400 for the whole request). It is dropped rather than carried because a carried part is re-spelled verbatim for the upstream wire and an OpenAI-shaped upstream answers it with its own 400, so carrying moved the failure downstream and failed over the whole target chain. Verified live: a Claude Code session whose history carried 965 thinking blocks now compacts and answers; the nine Anthropic block types all answer 200. The Responses `function_call` item and the Ollama / cursor / clova / kiro renderers remain open. | Code, in `crates/ar-translate/src/translate.rs`. |
| **D4** | **`grok-cli` dispatch: foreign reasoning stripping, tool-schema normalization, custom and namespace tools, per-user headers** | open (partly built) | The Responses wire, the Grok Build identity headers and the body repair are ported. The four items above are not, and live dispatch is unproven until a login exists. | The reference must be on disk first. |
| **D5** | **`kilocode` has no mechanism declared** | open | Its `oauth/` row is a `fail` whose fix names the YAML for either mechanism. The device flow and anonymous dispatch are ported and the editor header now reaches the wire from the catalog row. The reference has no kilocode-specific executor, so there is no further wire to port. | An operator's YAML choice. |
| **D6** | **`zenmux-free` auth is unverified on the Anthropic wire** | open | `zenmux-free` renders and posts the Messages body with the `anthropic-version: 2023-06-01` header, and auth is `Authorization: Bearer` (not `x-api-key`, because the Claude OAuth path shares the wire). **Not verified: no key to test with** — zenmux has inference locked for this account (403 `access_denied api_key_source: payg`). | A live key. Ask **Q1**. |
| **D7** | **`bedrock` and `gitlab-duo` route but are not verified live** | open | Both are built with unit tests and an axum mock over HTTP. `bedrock` authenticates with a Bedrock API key as `Authorization: Bearer` (no SigV4) against `POST {base}/model/{id}/converse[-stream]`, and decodes the `application/vnd.amazon.eventstream` frame stream. `gitlab-duo` posts to the `code_suggestions` monolith with a pasted token. Neither has been called against its provider. | A Bedrock key and region, and a GitLab Duo token. Asks **Q2** and **Q3**. |
| **D8** | **A custom `anthropic-compatible` node is accepted and named by `doctor`, then refused at dispatch** | open | The name-then-refuse shape is deliberate (the node is real, the wire is not). | A decision on whether to implement the wire or keep the refusal. |
| **D9** | **The `poll_state` column for the device flow** | open | The in-code seam `TODO(#F-MED-2-device)` at `crates/ar-keys/src/store.rs:423`: `poll_state TEXT NULL` is not there. | Code, in `ar-keys`. |

---

## E. Probes that need a live provider (not code)

| # | item | status | what is true now | unblock |
|---|---|---|---|---|
| **E1** | **The live `cline` stream has not been re-probed since docs/22** | open | Needs a live request through the released build. | A released binary (C1) and a live cline key. |
| **E2** | **The cline `{success,data}` envelope unwrap** | open | The 2026-10-18 probe of the API-key cline row found plain OpenAI SSE (44 frames, usage, `[DONE]`) and **no envelope**. | Waits for an **OAuth** cline session that streams the envelope. Not reachable with the API-key rows. |
| **E3** | **`kimi-k3` returns empty content about half the time** | open | Recorded as B2 in `docs/07-blockers.md` with the isolation steps. | A live probe with the current stack. |
| **E4** | **The `glm-5.3` heavy-reasoner trait** | open, **not a bug** | `max_tokens < ~1500` → empty content. Recorded in `AROUTE_BUGS.md` and in `docs/07`. | A known trait, not a defect. **Do not re-open it as one.** |

---

## F. The panel (`/ui`) — the full set

Detail in `docs/27-dashboard-contrast-and-upgrade-plan.md`; the plan in
`docs/plans/2026-10-19-ui-dashboard-upgrade.md`; the audit in
`docs/audit/2026-10-19-ui-dashboard-contrast.md`. Register rows `UI-00` … `UI-08`.

| # | item | status | what is true now |
|---|---|---|---|
| **F1** | **Close the unauthenticated write path** (`UI-00`) | **the code is fixed 2026-10-20; the ingress block is still the operator's** | The panel carries its own gate (`crates/ar-cli/src/webui/auth.rs`) with **three** boot-time states: `Unarmed` (no row — the loopback install), `Armed` (a row that decrypts — the API requires a token), and `Broken` (a row that will not decrypt — **writes refuse**, reads degrade). `AR-3` shipped: `webui.rs::refuse_if_broken` is one function every write handler calls, so "every write refuses" is a property of the class rather than a check one handler can forget. Verified by the HTTP tests (`a_broken_gate_should_refuse_a_write_and_admit_a_read`) and by a live browser against an armed instance. **The AR-2 half is NOT done**: the cloudflared ingress rule that 404s `/ui` is still staged on the VPS and still needs the operator's `sudo systemctl restart cloudflared`. Until that runs, the public `/ui` is reachable — it is now **gated** rather than **open**, which is a different thing, and the difference matters to whoever reads this row. |
| **F2** | **Gate the panel on the HTTP master** (`UI-01`) | **fixed 2026-10-20** | The `/ui` API is gated on the same bearer tokens `/v1` accepts (`execute:completions` or `write:*`; a `read:*` token is refused). The browser gets the token three ways: a paste-a-token field, `sessionStorage`, and a `?token=` first paint that is read once and **stripped from the address bar**. The page carries `Referrer-Policy: no-referrer` and `X-Frame-Options: DENY`. `/ui/` **serves** the page rather than redirecting, because a redirect drops the query the token arrives on and puts it in the access log. The guard (`webui.rs::ui_guard`) keeps the `Host` rebinding check and replaces the `Origin` check with the credential: armed → the credential decides alone; unarmed → the `Origin` decides alone (a 403 `cross_site_request`), which is the loopback install's only CSRF defence. |
| **F3** | **The accent contrast failure** (`UI-02`) | **fixed 2026-10-20** | The light band now carries `--amber-ink: #8a5a00`, and the two text users (`.star.on`, `.minted summary`) use it: **5.93:1** on white, up from 2.6:1. The amber FILL is unchanged (it is a button background, and `--on-amber` on it is 7.37:1). All 22 token pairs across both bands compute clean; `contrast.py --css` reports 0 failing pairs. |
| **F4** | **Honest states** (`UI-03`) | **fixed 2026-10-20** | Every pane now renders **loading / empty / error / populated** as four distinguishable states. Errors **persist until dismissed** (they carried an 8-second auto-hide that could swallow a failed write before it was read) and carry their own Dismiss button. The settings write **re-reads the file and compares** before it reports `ok`, and a mismatch is a refusal. The `?token=` is stripped from the URL so a live secret never sits in the address bar. |
| **F5** | **The operator's missing views** (`UI-04`) | **fixed 2026-10-20** | Four new views, each reading a real source rather than a guess: **Resilience** (`/ui/api/resilience`) reads the router's own three tables through a new `ar_route::Resilience::snapshot` (one lock per table, no probe spent — a status endpoint must not change the routing decision it reports); **Health** (`/ui/api/health`) asks the credential store about each credential and reports present / readable / broken, never the value; **Budgets** (`/ui/api/budgets`) compares each key's **cumulative** spend (`Ledger::spend`, the exact `SUM` query — not a truncated slice of the newest rows) against its `limits:` ceiling, and shows the provider allowance from the store's freshest quota snapshot; **per-combo spend**, which needed the ledger's new `combo` column because two combos may share a target and a join would then charge one request's spend to both. |
| **F6** | **A settings pane over the yaml** (`UI-05`) | **fixed 2026-10-20** | A settings pane over the **yaml-backed** sections only: `server:` and `limits.default`. The `server:` section is spliced **byte-exactly** (the same `splice_section` the other writers use, and the file is re-read to confirm the write landed). The `limits:` section is **re-rendered in the renderer's canonical form** — `splice_section` replaces the whole section, so the per-key rows come back in `import::limits::render`'s spelling rather than the hand-written one. That is the same F8 property, and it is why a write-path test compares **semantics**, not bytes. The per-model deadlines, the discovery overlay and the auth mode live in the **environment** (`AR_STREAM_TIMEOUT_SECS`, `AR_MODEL_DISCOVERY`, `AR_AUTH_MODE`), so the pane **shows** them with the variable that carries them named and does not offer to edit them — a form that wrote them to the yaml would edit a file nothing reads. A bad value is refused naming the field. |
| **F7** | **Craft** (`UI-06`) | **fixed 2026-10-20** | CRAFT **18/20**, no zero (the bar is 16), scored in both bands from the probe screenshots. C1 scale **1** (up from 0): the h1 is 54px over a 13.5px body, `scale=4x` at 1440 and 3.6x at 390 — the rubric's **middle** band, so it scores 1 and is reported as measured. What the change bought is real: the `type-scale` warn every probe run carried since phase A is **gone** (0 warns, not 1), and the panel reads as a designed surface rather than a document. The footer paths carry a `title` (they were clipped), the inputs are 28px (they were 19px), the table buttons are 27px and clear WCAG 2.5.8's 24px. **A pseudo-element faking a 44px target was tried and removed**: an invisible overlay on a dense table steals the click from the neighbouring cell's button. The full rubric, with one line of evidence per item, is in `docs/30-ui-production-grade.md` §4. |
| **F8** | **A "no-op" write still rewrites the file** | open | `POST /ui/api/combos` is a whole-section replace and the YAML renderer emits block-style lists where the hand-written file used flow-style, so posting the config's own combo list changed 39 lines and the `identical` short-circuit (`webui.rs:604`) did not fire. Semantically identical, not byte-identical. **Any write-path test must compare semantics, not bytes** — a test that saves "the same thing" will dirty the config. Unchanged by this pass: it is a property of the section-replace write, and the fix (a semantic comparison before the write) is a different change from the ones this pass made. |

---

## F2. The context window and the harness surfaces (2026-10-20)

Found while adding a model to the catalog. All four rows are **closed**; they are
recorded because each one is a way the same question ("how big a prompt may I
send?") gets a different answer depending on which surface asks.

| # | item | status | what is true now |
|---|---|---|---|
| **F2.1** | **A provider with no registry ceiling fell to the 128K floor** | **closed** | The chain is: the per-model figure models.dev published → the per-provider ceiling in `providerMeta.json` → the `ModelCard::UNKNOWN_CONTEXT` floor of 128K (`crates/ar-server/src/models.rs:144`). `providerMeta.json` carries **no** `contextLength` for `kilocode` or `nvidia` — 169 of its 276 providers have none, because OmniRoute's own registry entries declare none either (75 of 272 there). So those two providers' windows came only from the models.dev overlay, and **a failed discovery refresh dropped them to 128K**: the VPS log shows `model discovery refresh failed; serving the cached catalog` (the 5-second client timeout, `DISCOVERY_WAIT_SECS`, against a 5.8 MB document). Measured: with discovery on, `ctx-kilo` reported 1,000,000; with it off, 128,000. |
| **F2.2** | **The durable place for a window is the config, not the registry** | **closed** | `providerMeta.json` is **generated** — `aroute import --from omniroute` rewrites it wholesale from OmniRoute's tree — so a hand-edit there is clobbered on the next import. The combo's own `context_length:` is the operator-owned, durable place, and it **overrides** the reduction (`crates/ar-server/src/config.rs:970-973`). Every `nvidia`/`kilocode`-routed combo now carries one: `glm-5.3` 1M, `glm-5.3-flash` 1M, `step-5-preview` 1M, `beam-free` 1M, `minimax-m3.1-flash` 1M, `nemotron-3.5-super-vl` 1M, `laguna-s-2-1` 262144, `deepseek-v4-1-flash` 1M, `browser-stack-2` 1M. Verified with discovery **off**: every window survives. |
| **F2.3** | **The two static harness model lists had drifted** | **closed** | omp resolves the catalog live (`discovery: openai-models-list`) so it needed no edit; it shows all 21. opencode's `provider.ar.models` carried **12** of 21 (9 missing, including `browser-stack-2` and every `jev`/`clef`/`weaver`/decisions model) and jcode's `[[providers.omniroute.models]]` carried **20** of 21. The lists were hand-maintained. `~/.local/bin/harness-models-sync` now renders them from the live gateway — the authority — so the window is never a guess; `--check` reports drift and changes nothing. A **wrong** window is worse than a missing entry: the harness sizes a request off it and the upstream refuses one it would have accepted. |
| **F2.4** | **jcode read a token file the token script never wrote** | **closed** | jcode resolves a profile's `env_file` against its **config home**, which is `~/.config/jcode/` — not `~/.jcode/`, where `~/.jcode/config.toml` itself lives. `scripts/gate-token.sh` wrote the token to `~/.jcode/provider-omniroute.env`, so the file jcode actually read, `~/.config/jcode/provider-omniroute.env`, kept an old `sk-omni-` Dashboard key from 13:41. The symptom was a 401 `credential_rejected` on **every** jcode request while `gate-token.sh verify` said `ok` — because verify checked the file it wrote, not the file jcode read. The script now writes both paths and `verify` checks both; the stale file is gone. |

The general lesson, and the thing to check first next time: **a harness can hold
a valid token and still 401, because "valid" was measured against a file the
harness does not read.** A credential check is only evidence about the surface
that made the request.

---

## G. Not gaps — recorded so they are not re-litigated

Moved to `docs/kb/CLOSED.md` (append-only) or kept in the doc that owns them. The ones that
keep coming back:

- `/metrics` label cardinality cap; `x-ar-model` carrying the client's spelling;
  trace-channel lossiness and redb's exclusive lock; mid-stream failover after content
  flowed; pipeline/fusion semantics.
- The breaker tripping under repeated probing (`503 every provider in the chain is
  cooling down`) is the system working.
- `~/bin/ar` shadowing `/usr/bin/ar` — resolved; the binary is `aroute`.
- Discovery's memory cost (34 MiB config-only → 120 MiB with 9 715 models) is documented
  in the unit, not a defect.
- The `auto/*` scoring question is D1, not a re-litigation.

---

## H. How to work this list

1. **Read this doc before starting anything.** It is the state of every open item.
2. **Work the register**, not this doc: `TODO.md` has a row per work item, and
   `genome status <id> <state> --evidence <path>` is the supervised transition.
3. **When you close something,** change its status here **and** update the register row
   **and** append the verdict to `docs/kb/CLOSED.md` if it was tried and rejected. A row
   marked done here with a live register row is a lie; a register row closed with no entry
   here is invisible.
4. **Re-verify before you act.** Every status in this doc was measured on 2026-10-19; a
   parallel session was working in this repo at the same time, so re-check the state you
   are about to act on. A row that says `open` may have been closed in the last hour.
5. **A ruling the operator owns is not a task.** B1–B5 are in `docs/kb/ASKS.md` as Q7–Q9
   (and the older asks Q1–Q3 for the live provider keys). Record the answer with
   `genome q rule <id> "<ruling>" --applied <owner path>` and put it in the doc that owns
   the question.
