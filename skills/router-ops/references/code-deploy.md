# Code deploys — shipping a new `aroute` binary to one or more hosts

The config-side deploy runbook lives in
[`stack-reproposal-protocol.md`](stack-reproposal-protocol.md) §8. This file
is the **binary** runbook: when the fix is in Rust, not YAML. A config deploy
restarts a service; a code deploy replaces the executable on every host, and
the halves fail differently — a stale local binary is obvious, a stale remote
binary serves the bug to every remote client silently.

Host aliases, SSH targets, and which hosts exist are private: read them from
`$AR_OPS_OVERLAY` (or the deployment's own inventory). Below, `<remote>` is
whatever ssh alias the overlay declares; there may be zero, one, or several.

The service on each host is a user unit running
`aroute --config <config> serve` on loopback; the public path, if any, is a
tunnel or reverse proxy the overlay names.

## 0. Before building — pick the right base

A release tag can sit ahead of `main` (or behind it). Check, in order:

```sh
cd <repo checkout>
git status --short                     # know what is dirty; foreign work stays out of the commit
git log --oneline -3
aroute --version                       # local running version
ssh <remote> 'aroute --version'        # remote running version, per host
grep -m1 '^version' Cargo.toml         # source version must be >= deployed
```

If `Cargo.toml` is below a deployed version, find the real base before
building — do not bump the number to compensate.

## 1. Gates (run before any build)

```sh
cargo test --workspace --locked        # or at minimum: cargo test -p <touched crate>
cargo clippy --all-targets --all-features --locked -- -D warnings   # repo lint gate
cargo fmt --check                      # note: pre-existing drift can exist in committed files;
                                       # only YOUR files must come back clean
```

Repo conventions that bite: the `aroute` binary belongs to **`ar-cli`** —
always `cargo build --release -p ar-cli` (or the workspace). Building only a
library crate leaves `target/release/aroute` stale. Tests are
`verb_should_outcome_when_condition`; libs `#![deny(missing_docs)]`.

Per `AGENTS.md`: 2+ steps → todos; record the fix in the project's ledger /
worklog conventions, and add a regression entry when the bug class will
recur.

## 2. Build the artifacts

**Local (the host's own libc):**

```sh
cargo build --release -p ar-cli
# -> target/release/aroute
```

**Remote hosts on a different or older libc** (check `ldd --version` on the
target first — a local glibc build will NOT run on an older glibc):

```sh
rustup target add <remote-triple> --toolchain <pinned-toolchain>
RUSTFLAGS="-C target-cpu=<baseline>" cargo build --release -p ar-cli \
  --target <remote-triple>
# e.g. x86_64-unknown-linux-musl for a static binary that runs anywhere
```

The repo pins its toolchain in `rust-toolchain.toml`; the target's std
component must be added to **that** toolchain, not just `stable`.
Incremental rebuilds after a small change are minutes; a cold cross target
can take ~30 min. Verify before shipping:

```sh
file target/<triple>/release/aroute
# a musl build must say: static-pie linked
sha256sum target/<triple>/release/aroute   # record it
```

## 3. Deploy — verify on the host BEFORE the swap

Never copy straight over the live binary. The rule: **verify the artifact
runs on the target host first.**

```sh
scp target/<triple>/release/aroute <remote>:/tmp/aroute.new
ssh <remote> 'chmod +x /tmp/aroute.new && /tmp/aroute.new --version && ldd /tmp/aroute.new'
# expect: the new version  /  "statically linked"  (or "not a dynamic executable")
```

Then the swap, with a dated backup beside the binary:

```sh
ssh <remote> 'cp ~/.local/bin/aroute ~/.local/bin/aroute.pre-<tag>.bak && \
  install -m 755 /tmp/aroute.new ~/.local/bin/aroute && rm /tmp/aroute.new && \
  systemctl --user restart aroute.service && sleep 3 && \
  systemctl --user is-active aroute.service'
```

Local is the same shape minus the scp/verify-on-host step (backup
`~/.local/bin/aroute.pre-<tag>.bak`, `install -m 755`,
`systemctl --user restart aroute.service`).

**Do not use `aroute upgrade` for a working-tree build** — it fetches a
published release. `upgrade` is for release tags only; a commit that has not
shipped needs the manual path above.

## 4. Post-deploy verification — probe the actual bug, not just healthz

`active` + port listening is necessary, not sufficient. Re-run the
reproduction that motivated the deploy, on **each host**, through the real
client path:

```sh
# gate token for /v1 auth (path comes from the overlay / consumers.env)
T=$(cat "$AR_GATE_TOKEN_FILE")   # or however the overlay names it

# OpenAI dialect, streaming:
curl -sN --max-time 60 "$AR_BASE_URL/chat/completions" \
  -H "Authorization: Bearer $T" -H "Content-Type: application/json" \
  -d '{"model":"<lane>","messages":[{"role":"user","content":"..."}],"stream":true}'

# Responses dialect if the bug touched reframe:
curl -sN --max-time 60 "$AR_BASE_URL/responses" \
  -H "Authorization: Bearer $T" -H "Content-Type: application/json" \
  -d '{"model":"<lane>","input":"...","stream":true}'
```

On a remote host run the curl over `ssh <remote> 'curl ... 127.0.0.1:<port>
...'` (loopback only). Pipe through a small accumulator that joins
`delta.content` / `delta.reasoning_content` (chat) or
`response.output_text.delta` (responses) and asserts the **full** expected
string arrives — leading-token loss shows up exactly there. Then doctor and
harness checks on each host.

A code deploy does not touch `combos:`, so guard/drift canonicals do not
need re-arming — but run the drift check anyway if config files were
touched in the same session.

## 5. Record it

- Worklog entry: what shipped, per-host artifact hashes, backup names,
  verification evidence.
- Gap-ledger / TODO row status per the project's conventions.
- Regression entry in the skill's references if the bug class recurs.
- The decision log only if a lane/combo changed (a pure code deploy does
  not).
- Commits stay local until the operator asks for a push; releases go
  through the release workflow + tag, not hand-built artifacts.

## Failure modes seen (do not re-debug these)

- **glibc binary on an older-glibc host** → `GLIBC_x.y not found`; check
  `ldd --version` on the target. musl-static or nothing.
- **Building a library crate "succeeds" but the binary is stale** → the bin
  target lives in `ar-cli`.
- **Cross target missing on the pinned toolchain** → add it to the pinned
  toolchain, not `stable`; `rust-toolchain.toml` overrides anyway.
- **Artifact never executed on-host before swap** → the verify-first rule
  exists because a dynamically-linked artifact once shipped broken.
- **Service restart kills in-flight streams** → deploy in a quiet window;
  there is no hot reload.
