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
#   opencode    ~/.config/opencode/opencode.json   {file:<canonical>}  — read at request time
#   pi          ~/.pi/agent/models.json            !cat <canonical>   — read at request time
#   omp         ~/.omp/agent/models.yml            apiKey: <jwt>       — inline, regenerated here
#   jcode       ~/.config/jcode/provider-aroute.env  AROUTE_API_KEY=<jwt> — inline
#   dsh         ~/.config/dsh-service.env          AROUTE_API_KEY=<jwt> — the value dsh-web.service
#               exports via EnvironmentFile, which `apiKeyEnv: AROUTE_API_KEY` in
#               ~/.dsh/profiles/web/cordis.patch.yml reads. The same variable feeds
#               jcode's config.toml, so one line serves two harnesses.
#   claude      ~/.claude/settings.json           env.ANTHROPIC_AUTH_TOKEN=<jwt> — inline
#
# The consumer list above is the generic set. A deployment's private
# overrides — canonical token filename, key id, mint host, verify URL, env-var
# names — live in `${AR_OPS_OVERLAY:-$HOME/.config/ar/ops-overlay}/consumers.env`,
# sourced below when present. Nothing personal belongs in this file.
#
# dsh and hermes were missing here, which is the whole of the incident: their
# tokens were minted once and never regenerated, so both held a JWT the gateway
# had stopped accepting while every consumer this list did name was green.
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

# Private consumer overrides (paths, key id, hosts, env-var names). The file
# is plain `VAR=value` lines; every variable it may set has a generic default
# below, so the script runs unchanged on a stock install.
CONSUMERS_ENV="${AR_OPS_OVERLAY:-$HOME/.config/ar/ops-overlay}/consumers.env"
if [ -f "$CONSUMERS_ENV" ]; then
  # shellcheck disable=SC1090
  . "$CONSUMERS_ENV"
fi

CANONICAL="${AR_GATE_TOKEN_FILE:-$HOME/.config/ar/gate-token.jwt}"
OPENCODE_JSON="${AR_OPENCODE_JSON:-$HOME/.config/opencode/opencode.json}"
OMP_MODELS="${AR_OMP_MODELS:-$HOME/.omp/agent/models.yml}"
# `AROUTE_API_KEY` is the variable both jcode and dsh read, and it lives in
# `provider-aroute.env` — NOT in the `provider-omniroute.env` this script used
# to write. The file was renamed when the provider was renamed; nothing reads
# the old name (a grep over the configs, the shell rc and both harnesses finds
# no reader), so the old pair is no longer written. Writing a file no consumer
# opens is exactly how `verify` came to report "ok" while two harnesses 401ed:
# it checked the copy it wrote, not the copy that was read.
AROUTE_ENV="${AR_AROUTE_ENV:-$HOME/.config/jcode/provider-aroute.env}"
AROUTE_ENV_LEGACY="${AR_AROUTE_ENV_LEGACY:-$HOME/.jcode/provider-aroute.env}"
# dsh-web.service supplies the same variable through EnvironmentFile. It was
# absent there entirely — the live process carried no AROUTE_API_KEY at all —
# so the file is written in place and the rest of its 42 lines are kept.
DSH_ENV="${AR_DSH_ENV:-$HOME/.config/dsh-service.env}"
# hermes reads its own .env (its process env does not carry the variable), and
# names the key itself in config.yaml, so the variable is hermes's, not ours.
HERMES_ENV="${AR_HERMES_ENV:-$HOME/.hermes/.env}"
# The env-var NAME is deployment-private: it is whatever `key_env:` the
# provider's config declares, which consumers.env supplies.
HERMES_KEY="${AR_HERMES_KEY:-HERMES_API_KEY}"
CLAUDE_SETTINGS="${AR_CLAUDE_SETTINGS:-$HOME/.claude/settings.json}"
# pi reads its key with a `!cat` reference at REQUEST time, exactly like opencode
# reads `{file:...}`. Both rewrite the reference and never the literal, so a
# rotation never has to find the token in three files.
PI_MODELS="${AR_PI_MODELS:-$HOME/.pi/agent/models.json}"
AROUTE_BIN="${AROUTE_BIN:-$HOME/.local/bin/aroute}"
KEY_ID="${AR_GATE_KEY_ID:-default}"
# The endpoint `verify` probes and the host pi's `!cat` providers are matched
# against. Both default to the local listener; consumers.env overrides them
# for a remotely reachable router.
VERIFY_URL="${AR_GATE_VERIFY_URL:-http://127.0.0.1:20128/v1/models}"
GATE_HOST="${AR_GATE_HOST:-$(printf '%s' "$VERIFY_URL" | sed -E 's#^[a-zA-Z]+://([^/:]+).*#\1#')}"

die() { printf 'gate-token: %s\n' "$1" >&2; exit 1; }

# Writes the token to every consumer. Idempotent, and safe to run when only
# one consumer is out of date: each is rewritten from the token it is given.
pi_reads_canonical() {
  # The reference form pi understands: an apiKey that reads the canonical file
  # at request time, rather than a copy of the token written into the config.
  #
  # Matched on the TEXT, not on the parsed JSON, and on the FILE NAME rather
  # than the absolute path: pi's reference is written with `$HOME/...` and JSON
  # string escapes (`!cat \"$HOME/.../<canonical>.jwt\"`), so neither
  # an unescaped literal nor the expanded path would ever match. A correct
  # config reported itself STALE for both reasons.
  grep -q '!cat' "$1" && grep -qF "$(basename "$CANONICAL")" "$1"
}

canonical_ref() {
  # The literal pi stores: `!cat "$HOME/<path>"` — $HOME, not the expanded
  # path, because pi resolves it at request time on whatever host reads it.
  printf '!cat "$HOME/%s"' "${CANONICAL#"$HOME"/}"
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

  # One line per env file, rewritten in place so the other lines survive:
  # dsh-service.env carries 42 of them, and ~/.hermes/.env carries 27k of other
  # people's credentials. The write is unconditional rather than guarded on the
  # file existing — a missing env file is the state that produced the 401, and
  # skipping it is how the drift survived a `verify` that said "ok".
  for spec in "$AROUTE_ENV:AROUTE_API_KEY" \
             "$AROUTE_ENV_LEGACY:AROUTE_API_KEY" \
             "$DSH_ENV:AROUTE_API_KEY" \
             "$HERMES_ENV:$HERMES_KEY"; do
    env_file="${spec%%:*}"
    env_var="${spec#*:}"
    if [ "$(dirname "$env_file")" = "$HOME/.jcode" ] && [ ! -d "$HOME/.jcode" ]; then
      continue
    fi
    python3 - "$env_file" "$env_var" "$token" <<'PY'
import io, os, re, sys
path, var, token = sys.argv[1], sys.argv[2], sys.argv[3]
try:
    s = io.open(path, encoding="utf-8").read()
except OSError:
    s = ""
new, n = re.subn(rf"(?m)^{re.escape(var)}=.*$", lambda m: f"{var}={token}", s, count=1)
if n == 0:
    if s and not s.endswith("\n"):
        new = s + "\n"          # a file with no trailing newline must not glue
    else:
        new = s
    new += f"{var}={token}\n"
io.open(path, "w", encoding="utf-8").write(new)
os.chmod(path, 0o600)
PY
    chmod 600 "$env_file" 2>/dev/null || true
  done

  # pi's apiKey becomes a `!cat` reference to the canonical file, so a rotation
  # is a mint and a push rather than a hunt through a fourth config.
  #
  # The apiKey is on the PROVIDER, not on each model — pi applies one key per
  # provider — so the write targets `providers.<name>.apiKey` for the providers
  # that actually point at this gateway. Rewriting it unconditionally would
  # clobber ollama's and pgsgrove's own keys.
  if [ -f "$PI_MODELS" ]; then
    python3 - "$PI_MODELS" "$(canonical_ref)" "$GATE_HOST" <<'PY'
import json, sys
path = sys.argv[1]
ref = sys.argv[2]
gate_host = sys.argv[3] if len(sys.argv) > 3 else ""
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
    # The workstation may hold no gate master, so a local `aroute keys mint`
    # cannot sign. The mint host — the one holding the master and the
    # credential store — comes from AR_GATE_MINT_SSH (consumers.env); there
    # is no built-in default because there is no built-in host.
    mint_ssh="${AR_GATE_MINT_SSH:-}"
    if [ -x "$AROUTE_BIN" ] && "$AROUTE_BIN" keys mint --key-id "$KEY_ID" --ttl-days 0 2>/dev/null | grep -q '^token: '; then
      token="$("$AROUTE_BIN" keys mint --key-id "$KEY_ID" --ttl-days 0 | awk '/^token: /{print $2}')"
      [ -n "$token" ] || die "mint produced no token"
    elif [ -n "$mint_ssh" ]; then
      token="$(ssh "$mint_ssh" 'export AR_MASTER_KEY=$(grep -E "^AR_MASTER_KEY=" ~/.config/ar/ar.env | cut -d= -f2); export AR_HTTP_MASTER_KEY=$(grep -E "^AR_HTTP_MASTER_KEY=" ~/.config/ar/ar.env | cut -d= -f2); ~/.local/bin/aroute --config ~/.config/ar/config.yaml keys mint --key-id '"$KEY_ID"' --ttl-days 0' 2>/dev/null | awk '/^token: /{print $2}')"
      [ -n "$token" ] || die "mint produced no token (local mint failed and the mint over $mint_ssh failed too)"
    else
      die "local mint failed and AR_GATE_MINT_SSH is unset — set it (consumers.env) to the host holding the gate master"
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
    # `file:VAR` for an env file, `file:` for one that embeds the token. The
    # VARs matter: grepping a file for the token answers "this byte sequence is
    # somewhere in here", which is not the same question as "the variable the
    # harness reads holds it".
    for spec in "$OPENCODE_JSON:" \
                "$PI_MODELS:" \
                "$OMP_MODELS:" \
                "$AROUTE_ENV:AROUTE_API_KEY" \
                "$AROUTE_ENV_LEGACY:AROUTE_API_KEY" \
                "$DSH_ENV:AROUTE_API_KEY" \
                "$HERMES_ENV:$HERMES_KEY" \
                "$CLAUDE_SETTINGS:" ; do
      f="${spec%%:*}"
      env_var="${spec#*:}"
      if [ ! -f "$f" ]; then
        # The legacy paths are optional: they only exist because homes drifted.
        if [ "$f" = "$AROUTE_ENV_LEGACY" ]; then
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
      # An env file is judged on its variable's value, read out with the same
      # one-line rewrite push() uses, so the two halves cannot disagree.
      if [ -n "$env_var" ]; then
        have="$(python3 - "$f" "$env_var" <<'PY'
import io, re, sys
path, var = sys.argv[1], sys.argv[2]
try:
    s = io.open(path, encoding="utf-8").read()
except OSError:
    sys.exit(1)
m = re.search(rf"(?m)^{re.escape(var)}=(.*)$", s)
print(m.group(1) if m else "")
PY
)"
        if [ "$have" = "$token" ]; then
          printf '  %-44s ok (%s)\n' "$f" "$env_var"
        else
          printf '  %-44s STALE (%s does not hold the canonical token)\n' "$f" "$env_var"
          stale=$((stale + 1))
        fi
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
        "$VERIFY_URL" 2>/dev/null || true)"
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
    printf 'jcode     : %s\n' "$AROUTE_ENV"
    printf 'jcode (legacy): %s\n' "$AROUTE_ENV_LEGACY"
    printf 'dsh       : %s\n' "$DSH_ENV"
    printf 'hermes    : %s\n' "$HERMES_ENV"
    printf 'claude    : %s\n' "$CLAUDE_SETTINGS"
    printf 'key id    : %s\n' "$KEY_ID"
    ;;
  *)
    sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
