# Contributing

Read `AGENTS.md` first — it holds the enforced Rust disciplines — then
`docs/00-overview.md` through `docs/06-axi-mcp.md` before changing anything.

## Setup

```sh
cargo build -p ar-cli          # debug binary at target/debug/aroute
./target/debug/aroute doctor   # per-check report, never prints secrets
```

Toolchain is pinned by `rust-toolchain.toml`. `Cargo.lock` is committed —
build with `--locked`.

## Gates (all must pass before a PR)

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
scripts/leak-check.sh --strict
```

`scripts/leak-check.sh --strict` fails on **any** personal-infrastructure
string (hostnames, IPs, absolute home paths, lane names) or secret-shaped
value anywhere in the tree — the repo is meant to be publishable as-is.
Sanitize, don't exempt.

## Rules

- No `unwrap`/`expect` outside `#[cfg(test)]`; libs use `thiserror`, the
  binary `anyhow`.
- Minimal diffs; match the surrounding style (`//` why, `///` what/how).
- Never weaken the fail-closed paths: `free_only` gating, `INV-4`,
  `SecretScrubber`, the credential store's auth tag, or leak-check itself.
- Never commit secrets, real provider keys, or personal infrastructure
  details — `config.yaml` takes `$VAR` references only.
- New provider wire formats are ported from the reference sources named in
  `AGENTS.md`, never invented.
- Docs: update `docs/` and `TODO.md` when scope changes, before code.

## Pull requests

Keep PRs focused; describe the *why*. If a change touches routing, auth, the
credential store or the `/ui` gate, say so explicitly in the description —
those are the invariant-bearing surfaces. CI runs `cargo test` + `clippy`;
run the full gate list locally so `--strict` doesn't surprise you.
