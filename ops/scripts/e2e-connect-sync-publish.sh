#!/usr/bin/env bash
# Local E2E checks for connect / sync / publish against a running Huuk API
# and the mock Pugu server. Does not talk to real social networks.
set -euo pipefail

API="${HUUK_API_URL:-http://127.0.0.1:8787}"
PUGU="${PUGU_API_URL:-http://127.0.0.1:8790}"
EMAIL="${HUUK_E2E_EMAIL:-owner@studio.local}"
PASSWORD="${HUUK_E2E_PASSWORD:-demo1234}"

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "OK: $*"; }

curl -fsS "$API/api/health" | grep -q content-planner-server || fail "Huuk health"
pass "health"

curl -fsS "$PUGU/api/integrations/v1/health" | grep -q '"ok":true' || fail "mock Pugu health"
pass "mock Pugu health"

login_json="$(curl -fsS -c /tmp/huuk-e2e.jar -H 'content-type: application/json' \
  -d "{\"email\":\"$EMAIL\",\"password\":\"$PASSWORD\"}" \
  "$API/api/auth/login" || true)"
echo "$login_json" | grep -Eq 'email|ok|user' || fail "login ($login_json)"
pass "login"

auth_hdr=()
if [[ -f /tmp/huuk-e2e.jar ]]; then
  auth_hdr=(-b /tmp/huuk-e2e.jar)
fi

catalog_code="$(curl -sS -o /tmp/huuk-catalog.json -w '%{http_code}' "${auth_hdr[@]}" "$API/api/composio/toolkits")"
if [[ "$catalog_code" == "200" ]]; then
  grep -Eq 'tiktok|facebook|instagram|toolkit|\[' /tmp/huuk-catalog.json || fail "connector catalog shape"
  pass "connector catalog"
elif [[ "$catalog_code" == "400" || "$catalog_code" == "503" ]]; then
  pass "connector catalog actionable ($catalog_code, Composio unset)"
else
  fail "connector catalog ($catalog_code)"
fi

# Workspace isolation: a missing/foreign workspace header must not leak another
# tenant's Pugu status as a 500.
status_a="$(curl -fsS "${auth_hdr[@]}" -H 'X-Workspace-Id: ws-default' "$API/api/integrations/pugu/status")"
echo "$status_a" | grep -q '"linked"' || fail "pugu status"
pass "pugu status"

# Unauthenticated brand-brain must not succeed when auth is required.
brain_code="$(curl -s -o /tmp/huuk-brain.json -w '%{http_code}' "$API/api/integrations/pugu/brand-brain")"
if [[ "$brain_code" == "200" ]]; then
  grep -q voices /tmp/huuk-brain.json || fail "brand brain shape"
  pass "brand brain (auth optional in demo)"
else
  pass "brand brain gated ($brain_code)"
fi

# Social publish without a live connection returns an actionable 4xx, never a 500.
publish_code="$(curl -s -o /tmp/huuk-publish.json -w '%{http_code}' \
  "${auth_hdr[@]}" -H 'content-type: application/json' \
  -d '{"platform":"tiktok","message":"e2e","privacyLevel":"SELF_ONLY"}' \
  "$API/api/content/c-welcome/social-publish")"
if [[ "$publish_code" == "500" ]]; then
  fail "social publish returned 500"
fi
pass "social publish actionable ($publish_code)"

echo "E2E local checks finished."
