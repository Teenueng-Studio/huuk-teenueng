#!/usr/bin/env bash
# One command to run the whole local stack.
#
#   bun dev                         → Postgres + Rust API + Vue
#   bun run dev:local               → same stack, localhost only
#   bun run dev:mock                → Vue only, in-memory mock data (no backend), LAN-accessible
#   bun run app                     → Vue only, mock data, localhost
#
# Direct flags:
#   --mock    frontend only, in-memory mock (no backend)
#   --server  backend only
#   --db      start deploy/docker-compose.dev.yml postgres, run migrations, wire DATABASE_URL
#   --host    bind the API + Vite to 0.0.0.0 for LAN access
#             (both pick the next free port and Vite proxies /api)
#
# Ctrl+C stops the API and Vite. The dev Postgres container keeps running
# (data volume is reused on the next run).
set -euo pipefail
set -m  # job control: each background job becomes its own process group

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
PORT_WAS_SET=0
if [[ -n "${PORT:-}" ]]; then PORT_WAS_SET=1; fi
PORT="${PORT:-8787}"
VITE_PORT_WAS_SET=0
if [[ -n "${VITE_PORT:-}" ]]; then VITE_PORT_WAS_SET=1; fi
VITE_PORT="${VITE_PORT:-5173}"
HEALTH=""
MODE="all"
WITH_DB=0
LAN=0

for arg in "$@"; do
  case "$arg" in
    --mock) MODE="mock" ;;
    --server) MODE="server" ;;
    --app) MODE="mock" ;;
    --db) WITH_DB=1 ;;
    --host) LAN=1 ;;
    -h|--help)
      sed -n '2,17p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *) echo "unknown option: $arg (use --mock | --server | --db | --host)" >&2; exit 1 ;;
  esac
done

# Primary LAN address (the interface that would reach the internet), with a
# hostname -I fallback for hosts without `ip route`.
LAN_IP="$(ip route get 1.1.1.1 2>/dev/null | awk '{for (i = 1; i <= NF; i++) if ($i == "src") { print $(i + 1); exit }}')"
LAN_IP="${LAN_IP:-$(hostname -I 2>/dev/null | awk '{print $1}')}"
LAN_IP="${LAN_IP:-localhost}"

# The seeded demo account (data/.thont-seed-manifest.json) needs sessions to
# scope workspaces per account; demo mode alone would show every workspace.
AUTH_REQUIRED_WAS_SET=0
[[ -n "${AUTH_REQUIRED:-}" ]] && AUTH_REQUIRED_WAS_SET=1
AUTH_REQUIRED="${AUTH_REQUIRED:-0}"
if [[ "$AUTH_REQUIRED_WAS_SET" == "0" && -f "$ROOT/data/.thont-seed-manifest.json" ]]; then
  AUTH_REQUIRED=1
fi

SRV_PID=""
APP_PID=""
FRONTEND_REUSE=0
BACKEND_REUSE=0
# Kills a background job's whole process group (vite is a grandchild of bun, so a
# plain kill of $! would leave it running).
kill_tree() {
  local pid="$1"
  [[ -z "$pid" ]] && return 0
  kill -- -"$pid" 2>/dev/null || kill "$pid" 2>/dev/null || true
  for _ in $(seq 1 10); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill -9 -- -"$pid" 2>/dev/null || kill -9 "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
}
port_busy() {
  local port="$1"
  if command -v ss >/dev/null 2>&1; then
    ss -ltn "sport = :${port}" 2>/dev/null | grep -q LISTEN
  else
    (exec 3<>"/dev/tcp/127.0.0.1/${port}") 2>/dev/null
  fi
}
vite_running() {
  local port="$1"
  curl -sf "http://localhost:${port}/@vite/client" >/dev/null 2>&1 &&
    curl -sf "http://localhost:${port}/" 2>/dev/null | grep -qi 'huuk'
}
huuk_backend_on() {
  local port="$1"
  curl -sf --max-time 1 "http://localhost:${port}/api/health" 2>/dev/null |
    grep -q 'content-planner-server'
}
resolve_backend_port() {
  if huuk_backend_on "$PORT"; then
    BACKEND_REUSE=1
    HEALTH="http://localhost:${PORT}/api/health"
    return 0
  fi
  if [[ "$PORT_WAS_SET" == "1" ]]; then
    if port_busy "$PORT"; then
      echo "✖ backend : PORT=${PORT} is in use by another process" >&2
      echo "  stop it or run: PORT=8788 bun dev" >&2
      exit 1
    fi
    HEALTH="http://localhost:${PORT}/api/health"
    return 0
  fi
  local candidate
  for candidate in $(seq 8787 8799); do
    if huuk_backend_on "$candidate"; then
      PORT="$candidate"
      BACKEND_REUSE=1
      HEALTH="http://localhost:${PORT}/api/health"
      return 0
    fi
  done
  for candidate in $(seq 8787 8799); do
    if ! port_busy "$candidate"; then
      if [[ "$candidate" != "$PORT" ]]; then
        echo "! backend  : port ${PORT} is in use — using ${candidate}" >&2
      fi
      PORT="$candidate"
      HEALTH="http://localhost:${PORT}/api/health"
      return 0
    fi
  done
  echo "✖ backend  : no free port in 8787-8799" >&2
  exit 1
}
resolve_vite_port() {
  if vite_running "$VITE_PORT"; then
    FRONTEND_REUSE=1
    return 0
  fi
  if [[ "$VITE_PORT_WAS_SET" == "1" ]]; then
    if port_busy "$VITE_PORT"; then
      echo "✖ frontend : VITE_PORT=${VITE_PORT} is in use by another process" >&2
      exit 1
    fi
    return 0
  fi
  local candidate
  for candidate in $(seq 5173 5180); do
    if vite_running "$candidate"; then
      VITE_PORT="$candidate"
      FRONTEND_REUSE=1
      return 0
    fi
  done
  for candidate in $(seq 5173 5180); do
    if ! port_busy "$candidate"; then
      if [[ "$candidate" != "$VITE_PORT" ]]; then
        echo "! frontend : port ${VITE_PORT} is in use — using ${candidate}" >&2
      fi
      VITE_PORT="$candidate"
      return 0
    fi
  done
  echo "✖ frontend : no free Vite port in 5173-5180" >&2
  exit 1
}
cleanup() {
  kill_tree "$APP_PID"
  kill_tree "$SRV_PID"
}
trap cleanup EXIT INT TERM HUP

if [[ "$MODE" != "mock" ]]; then
  resolve_backend_port
fi
resolve_vite_port

# ---- local database (optional) ----
if [[ "$WITH_DB" == "1" && "$MODE" != "mock" ]]; then
  if [[ -n "${DATABASE_URL:-}" ]]; then
    echo "✔ database : using DATABASE_URL from the environment"
  elif command -v docker >/dev/null 2>&1; then
    DB_USER="${POSTGRES_USER:-huuk}"
    DB_PASSWORD="${POSTGRES_PASSWORD:-huuk_dev_password}"
    DB_NAME="${POSTGRES_DB:-huuk_db}"
    DB_PORT="${POSTGRES_PORT:-5432}"
    export DATABASE_URL="postgres://${DB_USER}:${DB_PASSWORD}@127.0.0.1:${DB_PORT}/${DB_NAME}"
    echo "▶ database : starting local postgres…"
    if docker compose -f "$ROOT/deploy/docker-compose.dev.yml" up -d postgres >/dev/null 2>&1; then
      ready=0
      for _ in $(seq 1 30); do
        if docker compose -f "$ROOT/deploy/docker-compose.dev.yml" exec -T postgres \
          pg_isready -U "$DB_USER" -d "$DB_NAME" >/dev/null 2>&1; then
          ready=1
          break
        fi
        sleep 1
      done
      if [[ "$ready" == "1" ]]; then
        echo "✔ database : postgres on 127.0.0.1:${DB_PORT}/${DB_NAME}"
      else
        echo "✖ database : postgres did not become ready; continuing with the JSON snapshot" >&2
        unset DATABASE_URL
      fi
    else
      echo "✖ database : could not start postgres; continuing with the JSON snapshot" >&2
      unset DATABASE_URL
    fi
  else
    echo "! database : docker not found; continuing with the JSON snapshot" >&2
  fi
fi

# ---- backend ----
if [[ "$MODE" != "mock" ]]; then
  if [[ "$BACKEND_REUSE" == "1" ]]; then
    echo "✔ backend  : already running on :${PORT} (reusing)"
    if [[ "$LAN" == "1" ]]; then
      echo "  note     : a reused backend keeps its old CORS list; restart it if LAN calls fail" >&2
    fi
  else
    echo "▶ backend  : building… (first run takes a minute)"
    cargo build --manifest-path "$ROOT/server/Cargo.toml" --quiet
    if [[ -n "${DATABASE_URL:-}" ]]; then
      echo "▶ backend  : migrating database…"
      DATABASE_URL="$DATABASE_URL" "$ROOT/server/target/debug/content-planner-server" \
        --run-migrations-only >/dev/null
    fi

    BIND="${BIND_ADDR:-127.0.0.1}"
    if [[ "$LAN" == "1" ]]; then
      BIND="0.0.0.0"
      export CORS_ORIGINS="http://localhost:${VITE_PORT},http://127.0.0.1:${VITE_PORT},http://${LAN_IP}:${VITE_PORT}"
      export FRONTEND_URL="http://${LAN_IP}:${VITE_PORT}"
    fi
    # Demo seed: known accounts + open registration. Secure cookies are off
    # because development is plain HTTP (including LAN IPs on a phone).
    if [[ -n "${DATABASE_URL:-}" ]]; then
      DATABASE_URL="$DATABASE_URL" PORT="$PORT" BIND_ADDR="$BIND" DEMO_MODE=1 COOKIE_SECURE=0 AUTH_REQUIRED="$AUTH_REQUIRED" \
        "$ROOT/server/target/debug/content-planner-server" &
    else
      PORT="$PORT" BIND_ADDR="$BIND" DEMO_MODE=1 COOKIE_SECURE=0 AUTH_REQUIRED="$AUTH_REQUIRED" \
        "$ROOT/server/target/debug/content-planner-server" &
    fi
    SRV_PID=$!

    for _ in $(seq 1 60); do
      if curl -sf "$HEALTH" >/dev/null 2>&1; then break; fi
      sleep 0.25
    done
    if ! curl -sf "$HEALTH" >/dev/null 2>&1; then
      echo "✖ backend  : failed to start on :${PORT}" >&2
      exit 1
    fi
    echo "✔ backend  : http://localhost:${PORT}"
    if [[ "$LAN" == "1" ]]; then
      echo "✔ backend  : http://${LAN_IP}:${PORT} (LAN)"
    fi
  fi
fi

if [[ "$MODE" == "server" ]]; then
  if [[ -n "$SRV_PID" ]]; then
    echo "… backend only — Ctrl+C to stop"
    wait "$SRV_PID"
  else
    echo "… backend already running on :${PORT}"
  fi
  exit 0
fi

# ---- frontend ----
if [[ "$MODE" == "mock" ]]; then
  unset VITE_API_URL || true
  unset VITE_API_PROXY || true
  echo "▶ frontend : mock data (no backend)"
else
  if [[ "$FRONTEND_REUSE" == "1" ]]; then
    echo "▶ frontend : reusing the running Vite instance"
  else
    export VITE_API_URL="/"
    export VITE_API_PROXY="http://127.0.0.1:${PORT}"
    echo "▶ frontend : same-origin /api via Vite proxy → http://127.0.0.1:${PORT}"
  fi
fi
echo "▶ frontend : http://localhost:${VITE_PORT}"
if [[ "$LAN" == "1" ]]; then
  echo "▶ frontend : http://${LAN_IP}:${VITE_PORT} (LAN — open this on your phone)"
fi

command -v bun >/dev/null 2>&1 || { echo "bun is required (https://bun.sh)"; exit 1; }
if [[ "$FRONTEND_REUSE" == "1" ]]; then
  echo "✔ frontend : already running on :${VITE_PORT} (reusing)"
  if [[ "$LAN" == "1" ]]; then
    echo "  note     : a reused Vite may not have been started with --host; restart it if LAN access fails" >&2
  fi
else
  if [[ "$LAN" == "1" ]]; then
    ( cd "$ROOT/app" && exec bun run dev -- --host --port "$VITE_PORT" ) &
  else
    ( cd "$ROOT/app" && exec bun run dev -- --port "$VITE_PORT" ) &
  fi
  APP_PID=$!
fi

if [[ -n "$APP_PID" ]]; then
  wait "$APP_PID"
elif [[ -n "$SRV_PID" ]]; then
  echo "… frontend was reused — Ctrl+C stops the backend started by this run"
  wait "$SRV_PID"
else
  echo "… all dev services were already running"
fi
