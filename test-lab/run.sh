#!/usr/bin/env bash
# Boot the full PiTether test lab locally (mock LLM + relay + Pi with the
# bridge extension + PWA), or build/run the containerised lab.
#
#   ./test-lab/run.sh            # local lab: setup + start all
#   ./test-lab/run.sh stop       # stop the local lab
#   ./test-lab/run.sh --container build|run|stop   # podman lab (CI)
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
chmod +x "$HERE/lab-ctl.sh"

case "${1:-up}" in
  up)
    "$HERE/lab-ctl.sh" setup
    "$HERE/lab-ctl.sh" start all
    cat <<EOF

PiTether test lab is up:
  PWA:      http://127.0.0.1:${WEB_PORT:-18081}/?relay=ws://127.0.0.1:${RELAY_PORT:-13075}/ws
  relay:    ws://127.0.0.1:${RELAY_PORT:-13075}/ws
  login:    ${LAB_USER:-lab} / ${LAB_PASS:-labpass}
  status:   test-lab/lab-ctl.sh status
EOF
    ;;
  stop) "$HERE/lab-ctl.sh" stop all ;;
  status) "$HERE/lab-ctl.sh" status ;;
  --container)
    "${2:?usage: run.sh --container build|run|stop}"
    shift 2 || true
    case "$1" in
      build) podman build -t pitether-lab -f "$HERE/Containerfile" "$HERE/.." ;;
      run)
        podman rm -f pitether-lab 2>/dev/null || true
        podman run -d --name pitether-lab \
          -p 127.0.0.1:${RELAY_PORT:-13075}:3075 \
          -p 127.0.0.1:${WEB_PORT:-18081}:8080 \
          pitether-lab
        echo "container lab running; relay on 127.0.0.1:${RELAY_PORT:-13075}, PWA on 127.0.0.1:${WEB_PORT:-18081}"
        ;;
      stop) podman rm -f pitether-lab ;;
      *) echo "unknown container verb" >&2; exit 2 ;;
    esac
    ;;
  *) echo "usage: run.sh [up|stop|status|--container build|run|stop]" >&2; exit 2 ;;
esac