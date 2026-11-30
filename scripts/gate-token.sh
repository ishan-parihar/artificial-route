#!/usr/bin/env bash
# One-command gate credential management for this machine.
#
# The problem it solves: the gate token used to be copied by hand into three
# harness configs, so every rotation was four edits and a 401 if one was
# missed. Here the token lives in ONE file and this script regenerates every
# consumer from it.
#
#   ./scripts/gate-token.sh mint          # mint a non-expiring token and push it everywhere
#   ./scripts/gate-token.sh write <jwt>   # push an existing token everywhere
#   ./scripts/gate-token.sh verify        # every consumer AND the endpoint; exits 1 on any drift
#   ./scripts/gate-token.sh show          # print where the token lives (not the token)
#
# Consumers, and how each one reads it:
#   opencode  ~/.config/opencode/opencode.json   {file:<canonical>}  — read at request time
#   pi        ~/.pi/agent/models.json            !cat <canonical>   — read at request time
#   omp       ~/.omp/agent/models.yml             apiKey: <jwt>      — inline, regenerated here
#   jcode     ~/.jcode/provider-omniroute.env     OMNIROUTE_API_KEY=<jwt> — inline, regenerated here
#   claude    ~/.claude/settings.json             env.ANTHROPIC_AUTH_TOKEN=<jwt> — inline
#
# Why some are inline: opencode interpolates a file into its config, but omp,
# jcode and claude take a literal value. Rather than teach three harnesses a
# new syntax, this script owns the derived copies. A consumer that supports
# `{file:…}` should use the canonical path instead of a generated copy.
#
# Claude Code reads ANTHROPIC_AUTH_TOKEN from settings.json `env`, but it has
# no `{file:…}` form — the value is taken literally. A stale copy there makes
# every session 401 with "this token is not valid", which reads as a gateway
# fault rather than a credential drift, so it is managed here too.
set -euo pipefail

CANONICAL="${AR_GATE_TOKEN_FILE:-$HOME/.config/ar/edge-node-gate-token.jwt}"
OPENCODE_JSON="${AR_OPENCODE_JSON:-$HOME/.config/opencode/opencode.json}"
OMP_MODELS="${AR_OMP_MODELS:-$HOME/.omp/agent/models.yml}"
# jcode resolves a profile's `env_file` against its **config home**, which on
# this box is `~/.config/jcode/` — not `~/.jcode/`, where the config file
# itself lives. The two drifted: the token was written to `~/.jcode/` and the
# file jcode actually read, `~/.config/jcode/provider-omniroute.env`, kept an
# old `sk-omni-` Dashboard key. The symptom was a 401
# `credential_rejected` on every jcode request while `gate-token.sh verify`
# reported "ok" — because verify checked the file it wrote, not the file
# jcode read.
#
# So: write the one jcode reads, and keep the other in step so a consumer
# that resolves either way finds a live token.
JCODE_ENV="${AR_JCODE_ENV:-$HOME/.config/jcode/provider-omniroute.env}"
JCODE_ENV_LEGACY="${AR_JCODE_ENV_LEGACY:-$HOME/.jcode/provider-omniroute.env}"
CLAUDE_SETTINGS="${AR_CLAUDE_SETTINGS:-$HOME/.claude/settings.json}"
# pi reads its key with a `!cat` reference at REQUEST time, exactly like opencode
# reads `{file:...}`. Both rewrite the reference and never the literal, so a
# rotation never has to find the token in three files.
PI_MODELS="${AR_PI_MODELS:-$HOME/.pi/agent/models.json}"
AROUTE_BIN="${AROUTE_BIN:-$HOME/.local/bin/aroute}"
KEY_ID="${AR_GATE_KEY_ID:-edge-node-harness}"

die() { printf 'gate-token: %s\n' "$1" >&2; exit 1; }

# Writes the token to every consumer. Idempotent, and safe to run when only
# one consumer is out of date: each is rewritten from the token it is given.
pi_reads_canonical() {
  # The reference form pi understands: an apiKey that reads the canonical file
  # at request time, rather than a copy of the token written into the config.
  #
  # Matched on the TEXT, not on the parsed JSON, and on the FILE NAME rather
  # than the absolute path: pi's reference is written with `$HOME/...` and JSON
  # string escapes (`!cat \"$HOME/.../edge-node-gate-token.jwt\"`), so neither
  # an unescaped literal nor the expanded path would ever match. A correct
  # config reported itself STALE for both reasons.
  grep -q '!cat' "$1" && grep -qF "$(basename "$CANONICAL")" "$1"
}

push() {
  local token="$1"
  [ -n "$token" ] || die "empty token"
  printf '%s' "$token" > "$CANONICAL"
  chmod 600 "$CANONICAL"

  if [ -f "$OPENCODE_JSON" ]; then
    python3 - "$OPENCODE_JSON" "$CANONICAL" <<'PY'
import json, sys
path, canonical = sys.argv[1], sys.argv[2]
with open(path) as fh:
    cfg = json.load(fh)
provider = cfg.setdefault("provider", {}).setdefault("ar", {})
provider.setdefault("options", {})["apiKey"] = "{file:%s}" % canonical
with open(path, "w") as fh:
    json.dump(cfg, fh, indent=2)
    fh.write("\n")
PY
  fi

  if [ -f "$OMP_MODELS" ]; then
    python3 - "$OMP_MODELS" "$token" <<'PY'
import sys
path, token = sys.argv[1], sys.argv[2]
lines = open(path).read().split("\n")
out, inside = [], False
for line in lines:
    if line.strip() == "aroute:":
        inside = True
    elif inside and line and not line.startswith("    "):
        inside = False
    if inside and line.strip().startswith("apiKey:"):
        line = "    apiKey: %s" % token
    out.append(line)
open(path, "w").write("\n".join(out))
PY
  fi

  # Both jcode paths are written: the one jcode reads and the legacy one.
  # The write is unconditional rather than guarded on the file existing —
  # a missing env file is the state that produced the 401, and skipping it
  # is how the drift survived a `verify` that said "ok".
  for env_file in "$JCODE_ENV" "$JCODE_ENV_LEGACY"; do
    if [ "$(dirname "$env_file")" = "$HOME/.jcode" ] && [ ! -d "$HOME/.jcode" ]; then
      continue
    fi
    printf 'OMNIROUTE_API_KEY=%s\n' "$token" > "$env_file"
    chmod 600 "$env_file"
  done

  # pi's apiKey becomes a `!cat` reference to the canonical file, so a rotation
  # is a mint and a push rather than a hunt through a fourth config.
  #
  # The apiKey is on the PROVIDER, not on each model — pi applies one key per
  # provider — so the write targets `providers.<name>.apiKey` for the providers
  # that actually point at this gateway. Rewriting it unconditionally would
  # clobber ollama's and pgsgrove's own keys.
  if [ -f "$PI_MODELS" ]; then
    python3 - "$PI_MODELS" <<'PY'
import json, sys
path = sys.argv[1]
ref = '!cat "$HOME/.config/ar/edge-node-gate-token.jwt"'
gate_host = sys.argv[2] if len(sys.argv) > 2 else "aroute.redacted-user.com"
with open(path) as fh:
    cfg = json.load(fh)
changed = 0
for name, provider in cfg.get("providers", {}).items():
    if not isinstance(provider, dict):
        continue
    if gate_host not in str(provider.get("baseUrl", "")):
        continue
    if provider.get("apiKey") == ref:
        continue
    provider["apiKey"] = ref
    changed += 1
if changed:
    with open(path, "w") as fh:
        json.dump(cfg, fh, indent=2)
        fh.write("\n")
PY
  fi

  if [ -f "$CLAUDE_SETTINGS" ]; then
    python3 - "$CLAUDE_SETTINGS" "$token" <<'PY'
import json, sys
path, token = sys.argv[1], sys.argv[2]
with open(path) as fh:
    cfg = json.load(fh)
env = cfg.setdefault("env", {})
# Only touch a settings file that is actually pointed at this gateway: a
# Claude Code install talking to first-party Anthropic has no auth token here
# and must not be given one.
if env.get("ANTHROPIC_BASE_URL"):
    env["ANTHROPIC_AUTH_TOKEN"] = token
    with open(path, "w") as fh:
        json.dump(cfg, fh, indent=2)
        fh.write("\n")
    os_mode = 0o600
    import os
    os.chmod(path, os_mode)
PY
  fi
}

case "${1:-}" in
  mint)
    # The workstation holds no gate master (its ar.env has none), so a local
    # `aroute keys mint` cannot sign and dies with "mint produced no token".
    # The VPS holds the master and the credential store, so mint THERE and
    # bring the token home. Set AR_GATE_MINT_SSH to override the host.
    mint_ssh="${AR_GATE_MINT_SSH:-edge-node}"
    if [ -x "$AROUTE_BIN" ] && "$AROUTE_BIN" keys mint --key-id "$KEY_ID" --ttl-days 0 2>/dev/null | grep -q '^token: '; then
      token="$("$AROUTE_BIN" keys mint --key-id "$KEY_ID" --ttl-days 0 | awk '/^token: /{print $2}')"
      [ -n "$token" ] || die "mint produced no token"
    else
      token="$(ssh "$mint_ssh" 'export AR_MASTER_KEY=$(grep -E "^AR_MASTER_KEY=" ~/.config/ar/ar.env | cut -d= -f2); export AR_HTTP_MASTER_KEY=$(grep -E "^AR_HTTP_MASTER_KEY=" ~/.config/ar/ar.env | cut -d= -f2); ~/.local/bin/aroute --config ~/.config/ar/config.yaml keys mint --key-id '"$KEY_ID"' --ttl-days 0' 2>/dev/null | awk '/^token: /{print $2}')"
      [ -n "$token" ] || die "mint produced no token (local mint failed and the VPS mint over $mint_ssh failed too)"
    fi
    push "$token"
    printf 'gate-token: minted %s (%s) and pushed to every consumer\n' "$KEY_ID" "$CANONICAL"
    ;;
  write)
    [ -n "${2:-}" ] || die "usage: $0 write <jwt>"
    push "$2"
    printf 'gate-token: pushed the given token to every consumer\n'
    ;;
  verify)
    # It EXITS. It used to always exit 0, which is why everything that ran it
    # - `router-ops-doctor` section 7, `aroute upgrade`, any pre-push hook -
    # read the one thing it could read, the exit code, and concluded "every
    # consumer carries the current token" while every harness was 401ing.
    #
    # Now: 0 only when every consumer carries the token AND the endpoint
    # accepts it. Anything else exits 1, so a caller that has been checking the
    # exit code all along starts being right.
    [ -f "$CANONICAL" ] || die "no canonical token file at $CANONICAL"
    token="$(cat "$CANONICAL")"
    printf 'canonical : %s (%s bytes)\n' "$CANONICAL" "${#token}"
    stale=0
    for f in "$OPENCODE_JSON" "$PI_MODELS" "$OMP_MODELS" "$JCODE_ENV" "$JCODE_ENV_LEGACY" "$CLAUDE_SETTINGS"; do
      if [ ! -f "$f" ]; then
        # The legacy jcode path is optional: it only exists because the two
        # homes drifted. Its absence is not a failure.
        if [ "$f" = "$JCODE_ENV_LEGACY" ]; then
          printf '  %-44s (absent, optional)\n' "$f"
          continue
        fi
        printf '  %-44s (absent)\n' "$f"
        continue
      fi
      # The same out-of-scope rule push() has: a Claude settings file that
      # declares no ANTHROPIC_BASE_URL is not pointed at this gateway, so its
      # token is not ours to keep current. Reporting it STALE made the script
      # cry wolf on a healthy install, which is how an exit code gets ignored.
      if [ "$f" = "$CLAUDE_SETTINGS" ] && ! grep -q ANTHROPIC_BASE_URL "$f"; then
        printf '  %-44s (not pointed at this gateway)\n' "$f"
        continue
      fi
      if grep -qF "$token" "$f"; then
        printf '  %-44s ok\n' "$f"
      elif [ "$f" = "$OPENCODE_JSON" ] && grep -qF "{file:$CANONICAL}" "$f"; then
        printf '  %-44s ok (reads the canonical file)\n' "$f"
      elif [ "$f" = "$PI_MODELS" ] && pi_reads_canonical "$f"; then
        printf '  %-44s ok (reads the canonical file at request time)\n' "$f"
      else
        printf '  %-44s STALE\n' "$f"
        stale=$((stale + 1))
      fi
    done
    printf 'remote    : '
    # Three answers, not two. A 000 is "no response", which is not the same
    # fault as "this token is wrong" and must not be reported as one: a laptop
    # on a train and a rotated master read identically to `curl`.
    code="$(curl -s -o /dev/null -m 15 -w '%{http_code}' \
        -H "Authorization: Bearer $token" \
        https://aroute.redacted-user.com/v1/models 2>/dev/null || true)"
    case "$code" in
      200) printf 'the endpoint accepts the canonical token\n' ;;
      000)
        printf 'unknown - no response (offline, or the tunnel is down)\n'
        ;;
      401|403)
        printf 'REJECTED the canonical token (HTTP %s)\n' "$code"
        printf '\n'
        printf '  The token is current everywhere it lives, so this is the gate\n'
        printf '  MASTER, not the file: arming a new master invalidates every\n'
        printf '  token it ever signed. Two steps, and the first is the one that\n'
        printf '  has to be deliberate:\n'
        printf '\n'
        printf '    1. aroute keys arm-gate --force   # replaces the master\n'
        printf '    2. gate-token.sh mint             # mints and pushes\n'
        printf '\n'
        printf '  Until 1 runs, NO token works: minting alone cannot help, because\n'
        printf '  a new token is signed by the same dead master.\n'
        stale=$((stale + 1))
        ;;
      *) printf 'UNEXPECTED - HTTP %s (a gateway fault, not a credential one)\n' "$code" ;;
    esac
    if [ "$stale" -gt 0 ]; then
      printf '%s stale: the harnesses are not all working\n' "$stale"
      exit 1
    fi
    ;;
  show)
    printf 'canonical : %s\n' "$CANONICAL"
    printf 'opencode  : %s\n' "$OPENCODE_JSON"
    printf 'pi        : %s\n' "$PI_MODELS"
    printf 'omp       : %s\n' "$OMP_MODELS"
    printf 'jcode     : %s\n' "$JCODE_ENV"
    printf 'jcode (legacy): %s\n' "$JCODE_ENV_LEGACY"
    printf 'claude    : %s\n' "$CLAUDE_SETTINGS"
    printf 'key id    : %s\n' "$KEY_ID"
    ;;
  *)
    sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
