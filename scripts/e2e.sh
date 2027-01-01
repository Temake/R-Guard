#!/usr/bin/env bash
# End-to-end check: start R-Guard and the fixture apps, let `rguard discover`
# write a scenario for each app, then run it. Fails if any flow fails.
#
# Needs: a built rguard, Python with fastapi + uvicorn, Node with the
# express-app fixture's dependencies installed (npm ci).
#   RGUARD_BIN=target/release/rguard E2E_USERS=300 E2E_CONCURRENCY=30 scripts/e2e.sh
set -euo pipefail

BIN=${RGUARD_BIN:-target/release/rguard}
OUT=${E2E_OUT:-e2e-out}
USERS=${E2E_USERS:-300}
CONCURRENCY=${E2E_CONCURRENCY:-30}
mkdir -p "$OUT"

cleanup() { kill $(jobs -p) 2>/dev/null || true; }
trap cleanup EXIT

# Waits until something accepts connections at the URL (any HTTP status).
wait_for() {
  for _ in $(seq 1 60); do
    if curl -s -o /dev/null --max-time 2 "$1"; then return 0; fi
    sleep 1
  done
  echo "timed out waiting for $1" >&2
  return 1
}

echo "== starting R-Guard"
"$BIN" > "$OUT/rguard.log" 2>&1 &
wait_for http://127.0.0.1:7878/health

echo "== starting fixture apps"
(cd tests/fixtures/fastapi-app && python -m uvicorn app.main:app --host 127.0.0.1 --port 8765) > "$OUT/fastapi.log" 2>&1 &
(cd tests/fixtures/express-app && node src/server.js) > "$OUT/express.log" 2>&1 &
wait_for http://127.0.0.1:8765/health
wait_for http://127.0.0.1:4765/api/account/me

status=0
for app in fastapi express; do
  echo
  echo "== $app: discover"
  "$BIN" discover "tests/fixtures/$app-app" -o "$OUT/$app.yaml" --force
  echo
  echo "== $app: run ($USERS users, $CONCURRENCY at a time)"
  if ! "$BIN" run "$OUT/$app.yaml" -n "$USERS" -c "$CONCURRENCY" --report "$OUT/$app-report.json"; then
    status=1
    echo "!! $app: some flows failed (see $OUT/$app-report.json and $OUT/$app.log)"
  fi
done
exit $status
