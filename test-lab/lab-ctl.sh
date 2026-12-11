#!/usr/bin/env bash
# PiTether test-lab control script: builds the stack, boots the components
# (mock LLM, relay, Pi with the bridge extension, PWA static server) and
# tracks PIDs under test-lab/.artifacts. Used directly by developers and by
# the Playwright E2E suite; run.sh is a thin wrapper.
#
# Components:  mock | relay | pi | web | all
# Verbs:       setup | start | stop | restart | kill | status | logs |
#              inject-rpc '<jsonl command>'   (send an RPC command to Pi)
set -euo pipefail

LAB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ART="$LAB_DIR/test-lab/.artifacts"
RUN="$ART/run"
LOGS="$ART/logs"
# Pi's stdin is this FIFO (not process substitution) so `inject-rpc` can
# write RPC commands into it from outside; a held-open writer keeps it from
# ever EOF-ing (EOF would make Pi exit).
PI_FIFO="$RUN/pi.stdin"
PI_WRITER_PID="$RUN/pi-writer.pid"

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

# The FIFO's held-open writer lives outside Pi's process group (it is a
# direct child of this script), so stop/kill must clean it up explicitly.
stop_pi_writer() {
  if [[ -f "$PI_WRITER_PID" ]]; then
    kill "$(cat "$PI_WRITER_PID")" 2>/dev/null || true
    rm -f "$PI_WRITER_PID"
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
  # stdin is the $PI_FIFO (see cmd_start pi for the writer setup): RPC mode
  # reads JSONL commands from it, `inject-rpc` writes into it, and the
  # held-open writer guarantees it never EOFs (EOF would make Pi exit).
  'cd "$1/workdir"; exec "$2" --mode rpc --no-session --model "mock/mock-chat" < "$3"'
  _ "$ART" "$PI_BIN" "$PI_FIFO"
)

# Prepare Pi's injectable stdin: a fresh FIFO plus a background writer that
# holds the write end open forever. The writer's open() blocks until Pi
# opens the read end, so starting it just before Pi is race-free (both are
# backgrounded; the kernel pairs them as soon as both ends exist).
start_pi_fifo() {
  rm -f "$PI_FIFO"
  mkfifo "$PI_FIFO"
  tail -f /dev/null >"$PI_FIFO" 2>/dev/null &
  echo $! >"$PI_WRITER_PID"
}

cmd_start() {
  local target="${1:-all}"
  case "$target" in
    mock) start_bg mock node "$LAB_DIR/test-lab/mock-llm/server.mjs" ;;
    relay) start_bg relay "$LAB_DIR/target/debug/pir" relay run \
      --data-dir "$ART/data" --bind "127.0.0.1:${RELAY_PORT}" ;;
    pi)
      start_pi_fifo
      start_bg pi "${PI_CMD[@]}"
      ;;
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
    pi) stop_one pi; stop_pi_writer ;;
    web) stop_one web ;;
    all)
      # Stop in reverse start order.
      stop_one web; stop_one pi; stop_pi_writer; stop_one relay; stop_one mock
      ;;
    *) echo "unknown component: $target" >&2; exit 2 ;;
  esac
}

cmd_kill() {
  local component="${1:?component required}"
  kill_group "$component" "-KILL"
  if [[ "$component" == "pi" ]]; then stop_pi_writer; fi
}

# Send one RPC command (a single JSONL record, no trailing newline needed)
# to the running lab Pi's stdin. Used by the E2E suite to simulate a
# LOCAL-initiated turn (input event source "rpc") without a browser.
cmd_inject_rpc() {
  local line="${1:?usage: lab-ctl.sh inject-rpc '<jsonl command>'}"
  if [[ ! -p "$PI_FIFO" ]]; then
    echo "[inject-rpc] pi stdin FIFO missing at $PI_FIFO — start the lab first" >&2
    exit 1
  fi
  printf '%s\n' "$line" >"$PI_FIFO"
  echo "[inject-rpc] injected"
}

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
  inject-rpc) cmd_inject_rpc "${2:?usage: lab-ctl.sh inject-rpc '<jsonl command>'}" ;;
  *) echo "unknown verb: $verb" >&2; exit 2 ;;
esac