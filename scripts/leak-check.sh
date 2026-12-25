#!/usr/bin/env bash
# leak-check.sh — guard against personal infrastructure strings leaking into
# the public tree.
#
# Two tiers:
#   HARD FAIL — hits in the public surface: crates/ar-cli, scripts,
#     config, skills, install.sh, README.md, ar.env.schema, .github.
#     Also hard-fails ANY tracked file for secret-shaped strings.
#   WARN ONLY — the same personal-infra patterns in historical docs,
#     research notes, TODO.md, and crates outside ar-cli (their test
#     fixtures are a known residual tracked separately).
#
# Usage:
#   scripts/leak-check.sh           exit 0 = no hard hits (warns allowed)
#   scripts/leak-check.sh --strict  exit 0 = zero hits of ANY tier —
#                                   personal strings fail everywhere,
#                                   not just the public surface.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

STRICT=0
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    *) echo "leak-check: unknown argument '$arg' (expected --strict)" >&2; exit 2 ;;
  esac
done

# Personal-infra patterns: hostnames, domains, IPs, ports, lane names,
# personal provider ids, personal absolute paths. Matched case-insensitively
# (-i) so mixed-case variants (edge-node, redacted-user, …) cannot slip past.
PERSONAL_RE='redacted-user|redacted|107\.173|00000|/home/user|edge-node|large-stack|small-stack|free-stack|paper-stack|aroute-watchdog|exp-systemone|exp-decisions|nvidia-decisions|REDACTED-PATH'

# Secret-shaped patterns: hard-fail in EVERY tracked file. The canonical
# documentation examples (sk-abcdef…, AKIAIOSFODNN7EXAMPLE — the strings the
# redactor's own tests use) are excluded: they are fixtures, not secrets.
SECRET_RE='sk-[A-Za-z0-9]{20,}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}|AKIA[0-9A-Z]{16}'
SECRET_OK='abcdef0123456789abcdef|AKIAIOSFODNN7EXAMPLE'

SELF="scripts/leak-check.sh"
HARD_RE='^(crates/ar-cli/|scripts/|config/|skills/|\.github/|install\.sh$|README\.md$|ar\.env\.schema$|SECURITY\.md$|CONTRIBUTING\.md$|config\.example\.yaml$|scripts/bootstrap\.sh$)'

hard=0; warn=0
mode=""
[ "$STRICT" -eq 1 ] && mode=" (--strict)"

while IFS= read -r f; do
  [ "$f" = "$SELF" ] && continue
  [ -f "$f" ] || continue

  # Secret scan: every tracked file.
  if grep -InE "$SECRET_RE" "$f" 2>/dev/null | grep -vE "$SECRET_OK" >/dev/null; then
    echo "HARD secret-shaped string in $f:"
    grep -InE "$SECRET_RE" "$f" | grep -vE "$SECRET_OK" | head -5 | sed 's/^/    /' || true
    hard=$((hard + 1))
    continue
  fi

  if ! grep -iInE "$PERSONAL_RE" "$f" >/dev/null 2>&1; then
    continue
  fi

  # --strict promotes every personal-string hit to a hard failure: the
  # warn tier exists for the transition, not as a permanent allowance.
  if [ "$STRICT" -eq 1 ] || printf '%s' "$f" | grep -qE "$HARD_RE"; then
    echo "HARD personal string in $f${mode}:"
    grep -iInE "$PERSONAL_RE" "$f" | head -10 | sed 's/^/    /' || true
    hard=$((hard + 1))
  else
    echo "WARN personal string in $f (historical/out-of-scope):"
    grep -iInE "$PERSONAL_RE" "$f" | head -5 | sed 's/^/    /' || true
    warn=$((warn + 1))
  fi
done < <(git ls-files --cached --others --exclude-standard)

echo "leak-check: $hard hard-hit file(s), $warn warn-only file(s)$mode"
[ "$hard" -eq 0 ]
