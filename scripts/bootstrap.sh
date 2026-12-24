#!/usr/bin/env bash
# bootstrap.sh — zero-to-serving cold start for Artificial Route.
#
# Creates the config/state directories, seeds config.yaml and ar.env from the
# shipped examples (never overwriting an existing file), optionally generates
# the master keys, installs the embedded router-ops skill, and runs doctor.
#
# Idempotent: every step is safe to re-run. No secret value is ever printed —
# generated keys are written to ar.env (mode 600) and only their names are
# echoed.
#
# Usage:
#   scripts/bootstrap.sh                 # dry-run safe: seeds files, no keys
#   scripts/bootstrap.sh --init-env      # also generates AR_MASTER_KEY and
#                                        # AR_HTTP_MASTER_KEY (64-hex each)
#   AROUTE=/path/to/aroute scripts/bootstrap.sh   # pick the binary explicitly
#
# Environment:
#   AR_CONFIG_DIR   default $HOME/.config/ar
#   AR_STATE_DIR    default $HOME/.local/state/ar
#   AROUTE          aroute binary (default: first on PATH)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

INIT_ENV=0
for arg in "$@"; do
  case "$arg" in
    --init-env) INIT_ENV=1 ;;
    -h|--help) sed -n '2,26p' "$0"; exit 0 ;;
    *) echo "bootstrap: unknown argument '$arg' (expected --init-env)" >&2; exit 2 ;;
  esac
done

CONFIG_DIR="${AR_CONFIG_DIR:-$HOME/.config/ar}"
STATE_DIR="${AR_STATE_DIR:-$HOME/.local/state/ar}"
OBS_DIR="$STATE_DIR/obs"
AROUTE_BIN="${AROUTE:-$(command -v aroute || true)}"

# Status goes to stderr so a `{ ... } > file` block can never leak a status
# line into the file it is writing.
say() { printf 'bootstrap: %s\n' "$*" >&2; }

# ── 1. directories ─────────────────────────────────────────────────────
install -d -m 0700 "$CONFIG_DIR" "$OBS_DIR"
say "dirs ready: $CONFIG_DIR (0700), $OBS_DIR (0700)"

CONFIG_YAML="$CONFIG_DIR/config.yaml"
AR_ENV="$CONFIG_DIR/ar.env"

# ── 2. config.yaml from the example — never overwrite ──────────────────
if [ -e "$CONFIG_YAML" ]; then
  say "keep    $CONFIG_YAML (already exists)"
else
  install -m 0600 "$REPO_ROOT/config.example.yaml" "$CONFIG_YAML"
  say "create  $CONFIG_YAML (0600) from config.example.yaml"
fi

# ── 3. ar.env — schema-documented names, values only via --init-env ────
if [ -e "$AR_ENV" ]; then
  say "keep    $AR_ENV (already exists)"
else
  {
    echo "# ar.env — Artificial Route environment file (mode 600, never commit)."
    echo "# Schema: ar.env.schema in the repo. \$VAR refs in config.yaml resolve"
    echo "# from this file. Uncomment and fill what you use; never commit values."
    echo "#"
    if [ "$INIT_ENV" -eq 1 ]; then
      echo "AR_MASTER_KEY=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
      echo "AR_HTTP_MASTER_KEY=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
      echo "# provider keys — uncomment the ones your config.yaml references:"
      echo "# AR_KEY_GEMINI="
      echo "# AR_KEY_NVIDIA="
      echo "# AR_KEY_GROQ="
      echo "# AR_KEY_OPENROUTER="
      say "create  $AR_ENV (0600) with fresh AR_MASTER_KEY/AR_HTTP_MASTER_KEY (values not shown)"
    else
      echo "# AR_MASTER_KEY=        # 64-hex; generate with: scripts/bootstrap.sh --init-env"
      echo "# AR_HTTP_MASTER_KEY=   # 64-hex; same"
      echo "# AR_KEY_GEMINI="
      echo "# AR_KEY_NVIDIA="
      echo "# AR_KEY_GROQ="
      echo "# AR_KEY_OPENROUTER="
      say "create  $AR_ENV (0600) template — rerun with --init-env to generate master keys"
    fi
  } > "$AR_ENV"
  chmod 600 "$AR_ENV"
fi

# ── 4. embedded router-ops skill ───────────────────────────────────────
if [ -n "$AROUTE_BIN" ] && [ -x "$AROUTE_BIN" ]; then
  "$AROUTE_BIN" skill install || say "warn    skill install failed (non-fatal)"
else
  say "skip    aroute binary not found on PATH — install it, then run: aroute skill install"
fi

# ── 5. doctor — config + gate check, secrets never printed ─────────────
if [ -n "$AROUTE_BIN" ] && [ -x "$AROUTE_BIN" ]; then
  say "doctor:"
  # shellcheck disable=SC1090
  set -a; [ -f "$AR_ENV" ] && . "$AR_ENV"; set +a
  "$AROUTE_BIN" --config "$CONFIG_YAML" doctor || say "warn    doctor reported findings above"
else
  say "skip    doctor (no aroute binary)"
fi

cat <<EOF

bootstrap: done.
Next:
  1. Put provider keys in $AR_ENV (AR_KEY_GEMINI, AR_KEY_NVIDIA, AR_KEY_GROQ, ...)
  2. Serve:  aroute --config $CONFIG_YAML serve        # loopback :20128
  3. Check:  curl -s localhost:20128/healthz
EOF
