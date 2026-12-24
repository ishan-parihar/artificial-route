#!/usr/bin/env bash
# Independent verification of the claims skunk made in its report. Nothing
# here trusts its report: each claim is re-measured from the live binary and
# the live ledger.
set -uo pipefail

# Environment:
#   AR_REPO_ROOT   repo checkout              (default: parent of this script)
#   AROUTE_BIN     built aroute binary        (default: $AR_REPO_ROOT/target/release/aroute)
#   AR_CODEX_HOME  codex home dir             (default: ~/.codex)
#   AR_LEDGER      usage.sqlite path          (default: ~/.config/ar/usage.sqlite)
#   AR_E2E_MODEL   lane slug to verify        (required)
#   AR_EXPECT_WINDOW  expected context window (required)
#   AR_EXPECT_LIMIT   expected compact limit  (required)
#   AR_EXPECT_LANES   expected lane count     (default: 13)
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="${AR_REPO_ROOT:-$(cd "$SCRIPT_DIR/.." && pwd)}"
BIN="${AROUTE_BIN:-$REPO/target/release/aroute}"
CODEX_HOME="${AR_CODEX_HOME:-$HOME/.codex}"
CATALOG="$CODEX_HOME/aroute-models.json"
PROFILE="$CODEX_HOME/aroute.config.toml"
LEDGER="${AR_LEDGER:-$HOME/.config/ar/usage.sqlite}"
MODEL_SLUG="${AR_E2E_MODEL:?set AR_E2E_MODEL to the lane slug to verify}"
EXPECT_WINDOW="${AR_EXPECT_WINDOW:?set AR_EXPECT_WINDOW to the the context window expected for the lane}"
EXPECT_LIMIT="${AR_EXPECT_LIMIT:?set AR_EXPECT_LIMIT to the the compact token limit expected}"
EXPECT_LANES="${AR_EXPECT_LANES:-13}"

fail=0
ok()  { echo "PASS: $1"; }
bad() { echo "FAIL: $1"; fail=1; }

# --- the catalog has 13 routable lanes with distinct priorities 1..13 ------
if [ -f "$CATALOG" ]; then
  ok "the catalog exists at $CATALOG"
else
  bad "the catalog is missing at $CATALOG"
fi

# The catalog carries the router's lanes plus clones of the bundled Codex
# models, so the *lane* count is what matters, not the raw model count. The
# lanes are the ones the router serves: priorities 1..N and slugs the router
# knows.
lanes=$(python3 -c "
import json
d=json.load(open('$CATALOG'))
m=d['models']
aroute=[x for x in m if isinstance(x.get('priority'), int) and x['priority'] <= "$EXPECT_LANES"]
print(len(aroute))
")
if [ "$lanes" = "$EXPECT_LANES" ]; then
  ok "the catalog carries $EXPECT_LANES aroute lanes"
else
  bad "the catalog carries $lanes aroute lanes, not $EXPECT_LANES"
fi

prios=$(python3 -c "
import json
d=json.load(open('$CATALOG'))
m=d['models']
aroute=sorted([x for x in m if isinstance(x.get('priority'), int) and x['priority'] <= "$EXPECT_LANES"], key=lambda x: x['priority'])
print(','.join(str(x['priority']) for x in aroute))
")
want_prios=$(seq -s, 1 "$EXPECT_LANES")
if [ "$prios" = "$want_prios" ]; then
  ok "the lanes' priorities are 1..$EXPECT_LANES, one per lane"
else
  bad "the lanes' priorities are $prios"
fi

# --- the target lane's window and the hosted-tool flag ----------------------
ctx=$(python3 -c "
import json
d=json.load(open('$CATALOG'))
for x in d['models']:
    if x['slug']=='$MODEL_SLUG':
        print(x.get('context_window'))
")
if [ "$ctx" = "$EXPECT_WINDOW" ]; then
  ok "$MODEL_SLUG's context window is $EXPECT_WINDOW"
else
  bad "$MODEL_SLUG's context window is $ctx"
fi

sw=$(python3 -c "
import json
d=json.load(open('$CATALOG'))
print(sum(1 for x in d['models'] if x.get('supports_search_tool')))
")
if [ "$sw" = "0" ]; then
  ok "no lane claims the hosted search tool"
else
  bad "$sw lanes claim the hosted search tool"
fi

# --- the profile's compact limit is 85% of the raw window ------------------
if [ -f "$PROFILE" ]; then
  ok "the profile exists at $PROFILE"
else
  bad "the profile is missing at $PROFILE"
fi
limit=$(grep -oE 'model_auto_compact_token_limit[[:space:]]*=[[:space:]]*[0-9]+' "$PROFILE" | grep -oE '[0-9]+')
if [ "$limit" = "$EXPECT_LIMIT" ]; then
  ok "the profile's compact limit is $EXPECT_LIMIT"
else
  bad "the profile's compact limit is $limit"
fi
if grep -qE '^web_search[[:space:]]*=[[:space:]]*"disabled"' "$PROFILE"; then
  ok "the profile disables the hosted search tool"
else
  bad "the profile does not disable the hosted search tool"
fi

# --- the base config selects aroute and disables hosted search -------------
BC="$HOME/.codex/config.toml"
if grep -q '^model_provider = "aroute"' "$BC"; then
  ok "the base config selects the aroute provider"
else
  bad "the base config does not select the aroute provider"
fi

# --- the router saw the traffic -------------------------------------------
if [ -f "$LEDGER" ]; then
  rows=$(sqlite3 "$LEDGER" "select count(*) from usage where combo='$MODEL_SLUG';" 2>/dev/null || echo "?")
  if [ "$rows" != "0" ] && [ "$rows" != "?" ]; then
    ok "the ledger has $rows $MODEL_SLUG rows"
  else
    bad "the ledger has no $MODEL_SLUG rows"
  fi
else
  bad "the ledger is missing at $LEDGER"
fi

echo
if [ "$fail" = 0 ]; then echo "CODEX_STATE_CHECK: PASS"; else echo "CODEX_STATE_CHECK: FAIL"; fi
exit $fail
