#!/usr/bin/env bash
# PiTether test-lab control script: builds the stack, boots the components
# (mock LLM, relay, Pi with the bridge extension, PWA static server) and
# tracks PIDs under test-lab/.artifacts. Used directly by developers and by
# the Playwright E2E suite; run.sh is a thin wrapper.
#
# Components:  mock | relay | pi | web | all
# Verbs:       setup | start | stop | restart | kill | status | logs
set -euo pipefail

LAB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ART="$LAB_DIR/test-lab/.artifacts"
RUN="$ART/run"
LOGS="$ART/logs"

RELAY_PORT="${RELAY_PORT:-13075}"
MOCK_PORT="${MOCK_PORT:-18099}"
# Default 18081 (not 8080): 8080 is commonly taken on dev hosts; the lab must
# never silently EADDRINUSE and serve the wrong app to the E2E suite.
WEB_PORT="${WEB_PORT:-18081}"
LAB_USER="${LAB_USER:-lab}"
LAB_PASS="${LAB_PASS:-labpass}"
# Pin the lab's room explicitly: the bridge would otherwise derive one from
# the working directory (multi-instance support). The E2E suite (rooms.spec)
# needs a known room name to test the one-bridge-per-room invariant.
LAB_ROOM="${LAB_ROOM:-default}"
CARGO="${CARGO:-cargo}"
TRUNK="${TRUNK:-trunk}"
PI_BIN="${PI_BIN:-$(command -v pi || echo "$HOME/.pi/agent/bin/pi")}"

mkdir -p "$RUN" "$LOGS"
export MOCK_PORT RELAY_PORT WEB_PORT LAB_USER LAB_PASS LAB_ROOM

lab_export_env() {
  export PI_CODING_AGENT_DIR="$ART/pi"
  export PITETHER_BRIDGE_CONFIG="$ART/bridge.json"
}
lab_export_env

pidfile() { echo "$RUN/$1.pid"; }

start_bg() {
  local name="$1"; shift
  local logfile="$LOGS/$name.log"
  # setsid: each component leads its own process/session group, so stop can
  # kill the whole tree (shell wrappers, exec'd children) via kill -- -PGID.
  setsid "$@" >"$logfile" 2>&1 &
  echo $! >"$(pidfile "$name")"
  echo "[$name] started pid $(cat "$(pidfile "$name")") (log: $logfile)"
}

kill_group() {
  local name="$1" sig="$2"
  local pf; pf="$(pidfile "$name")"
  [[ -f "$pf" ]] || { echo "[$name] not running"; return; }
  local pid; pid="$(cat "$pf")"
  kill "$sig" -- "-$pid" 2>/dev/null || kill "$sig" "$pid" 2>/dev/null || true
  if [[ "$sig" == "-TERM" ]]; then
    for _ in $(seq 1 20); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.2
    done
  fi
  kill -9 -- "-$pid" 2>/dev/null || kill -9 "$pid" 2>/dev/null || true
  rm -f "$pf"
  echo "[$name] stopped"
}

stop_one() { kill_group "$1" "-TERM"; }

# SIGKILL without cleanup — for the mid-turn disconnect E2E case.
kill_one() {
  local name="$1"
  local pf; pf="$(pidfile "$name")"
  if [[ -f "$pf" ]]; then
    kill -9 "$(cat "$pf")" 2>/dev/null || true
    rm -f "$pf"
    echo "[$name] killed"
  else
    echo "[$name] not running"
  fi
}

status_one() {
  local name="$1"
  local pf; pf="$(pidfile "$name")"
  if [[ -f "$pf" ]] && kill -0 "$(cat "$pf")" 2>/dev/null; then
    echo "[$name] running pid $(cat "$pf")"
  else
    echo "[$name] stopped"
  fi
}

cmd_setup() {
  echo "[setup] building relay + pir"
  (cd "$LAB_DIR" && "$CARGO" build -p pitether-relay -p pir)

  if command -v "$TRUNK" >/dev/null 2>&1; then
    echo "[setup] building PWA (trunk)"
    (cd "$LAB_DIR/client" && "$TRUNK" build)
  else
    echo "[setup] WARNING: trunk not found; skipping PWA build" >&2
  fi

  mkdir -p "$ART/pi/extensions" "$ART/workdir" "$ART/data"

  # Fixture the mock LLM's canned `read` tool call targets.
  echo "PiTether lab notes: file contents verified." >"$ART/workdir/NOTES.md"

  echo "[setup] writing mock-provider models.json"
  cat >"$ART/pi/models.json" <<EOF
{
  "providers": {
    "mock": {
      "baseUrl": "http://127.0.0.1:${MOCK_PORT}/v1",
      "api": "openai-completions",
      "apiKey": "mock",
      "models": [
        {
          "id": "mock-chat",
          "name": "Mock Chat",
          "reasoning": false,
          "input": ["text"],
          "contextWindow": 128000,
          "maxTokens": 4096
        }
      ]
    }
  }
}
EOF

  echo "[setup] linking bridge extension into agent dir"
  rm -rf "$ART/pi/extensions/pitether"
  ln -s "$LAB_DIR/bridge" "$ART/pi/extensions/pitether"

  echo "[setup] pir setup (user=$LAB_USER)"
  "$LAB_DIR/target/debug/pir" setup \
    --data-dir "$ART/data" \
    --username "$LAB_USER" \
    --password "$LAB_PASS" \
    --non-interactive \
    --bind "127.0.0.1:${RELAY_PORT}" \
    --room "$LAB_ROOM" \
    --bridge-config "$ART/bridge.json"
}

# NOTE: start_bg execs real commands under setsid (shell functions cannot
# be exec'd), so each component is a plain argv array here.
PI_CMD=(
  bash -c
  # Keep stdin open (RPC mode reads JSONL commands; nothing writes to it in
  # the lab, but EOF would make Pi exit). Process substitution (not a pipe)
  # keeps the pid pointing at Pi's process group.
  'cd "$1/workdir"; exec "$2" --mode rpc --no-session --model "mock/mock-chat" < <(tail -f /dev/null)'
  _ "$ART" "$PI_BIN"
)

cmd_start() {
  local target="${1:-all}"
  case "$target" in
    mock) start_bg mock node "$LAB_DIR/test-lab/mock-llm/server.mjs" ;;
    relay) start_bg relay "$LAB_DIR/target/debug/pir" relay run \
      --data-dir "$ART/data" --bind "127.0.0.1:${RELAY_PORT}" ;;
    pi) start_bg pi "${PI_CMD[@]}" ;;
    web) start_bg web env STATIC_PORT="$WEB_PORT" \
      STATIC_ROOT="$LAB_DIR/client/dist" node "$LAB_DIR/test-lab/static-server.mjs" ;;
    all)
      cmd_start mock
      cmd_start relay
      # Give the relay a moment before the bridge dials in.
      sleep 0.5
      cmd_start pi
      cmd_start web
      ;;
    *) echo "unknown component: $target" >&2; exit 2 ;;
  esac
}

cmd_stop() {
  local target="${1:-all}"
  case "$target" in
    mock) stop_one mock ;;
    relay) stop_one relay ;;
    pi) stop_one pi ;;
    web) stop_one web ;;
    all)
      # Stop in reverse start order.
      stop_one web; stop_one pi; stop_one relay; stop_one mock
      ;;
    *) echo "unknown component: $target" >&2; exit 2 ;;
  esac
}

cmd_kill() { kill_group "${1:?component required}" "-KILL"; }

cmd_status() {
  for c in mock relay pi web; do status_one "$c"; done
}

cmd_logs() {
  local name="${1:?component required}"
  exec tail -n 200 -f "$LOGS/$name.log"
}

verb="${1:?usage: lab-ctl.sh <setup|start|stop|restart|kill|status|logs> [component]}"
target="${2:-}"
case "$verb" in
  setup) cmd_setup ;;
  start) cmd_start "${target:-all}" ;;
  stop) cmd_stop "${target:-all}" ;;
  restart) cmd_stop "${target:-all}"; cmd_start "${target:-all}" ;;
  kill) cmd_kill "${target:?component required}" ;;
  status) cmd_status ;;
  logs) cmd_logs "${target:?component required}" ;;
  *) echo "unknown verb: $verb" >&2; exit 2 ;;
esac