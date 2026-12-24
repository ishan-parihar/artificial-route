# Security Policy

## Supported versions

Only the latest release is supported. Artificial Route moves fast and the
routing tables, credential store and gate logic change between releases — run
`aroute upgrade` (or re-run `install.sh`) to stay current.

## Reporting a vulnerability

Please do **not** open a public issue for a security report. Report privately:

- GitHub: [private vulnerability reporting](https://github.com/ishan-parihar/artificial-route/security/advisories/new)
  on this repository (preferred — encrypted, tracked), or
- Email the maintainer listed in `git log` / the release notes.

Include: affected version (`aroute --version`), configuration shape (redact
all key values), reproduction steps, and impact. Expect an acknowledgement
within a few days.

## Security model — read before exposing this

Artificial Route is a **single-tenant, same-host trust boundary** proxy. It is
built to be correct about secrets, not to survive a hostile local user:

- **Secrets live in the environment or the credential store, never in
  `config.yaml`.** `keys:` entries are `$VAR` references; `aroute doctor`
  reports resolution state without printing values. `credentials.db` is
  encrypted at rest under `AR_MASTER_KEY` (32 bytes, 64-hex).
- **`ar.env.schema` is the contract** for every `AR_*` variable: names,
  formats, sensitivity. `SecretScrubber` redacts credential-shaped strings
  from logs, traces and error bodies — treat any path that bypasses it as a
  bug worth reporting.
- **The `limits:` block is opt-in.** With no `limits:` in config, there are
  no spend ceilings — the proxy forwards whatever the provider keys allow.
  Dollar/token caps are your policy, not a built-in default.
- **`free_only: true` on a combo is a hard gate**: legs whose `(provider,
  model)` pair cannot prove a free tier are removed before ranking, and an
  exhausted gate answers 503 — it never falls through to a paid leg.
- **HTTP auth is default-deny on non-loopback binds.** `AR_AUTH_REQUIRED`,
  `AR_EDGE=tunnel`, and the `/ui` panel's own gate are the enforcement
  points; `aroute doctor`'s `gate` row reports whether the gate row decrypts.
  If the store's gate row exists but will not decrypt, the panel refuses all
  writes — a broken gate fails closed, not open.

### Honest limitations

- Loopback (`127.0.0.1`) is the supported default. Binding `0.0.0.0` without
  `AR_AUTH_REQUIRED=true` or an edge tunnel is **your** foot-gun; the binary
  will not stop you.
- Provider keys transit this process in memory by design (it is a proxy).
  Anyone who can read the process memory or the env file owns the keys.
- The `/ui` control page can mint `/v1` tokens and rewrite `config.yaml`.
  It carries its own bearer gate precisely because of that — do not expose
  `/ui` without it.
- Prompt-injection screening (`INPUT_SANITIZER_MODE`) defaults to `warn`:
  matches are logged, requests still forward. Set `block` if you need
  refusal.

## Scope

In scope: this repository's code, `install.sh`, `scripts/`, the embedded
`router-ops` skill, and `ar.env.schema`. Out of scope: the providers
themselves, your edge/tunnel configuration, and third-party dashboards the
proxy interoperates with.
