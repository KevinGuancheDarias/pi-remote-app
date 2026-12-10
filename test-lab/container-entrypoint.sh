#!/usr/bin/env bash
# Container entrypoint: one-shot setup, then all four lab components
# (mock LLM, relay, Pi with the bridge extension, static PWA server).
set -euo pipefail

RELAY_PORT="${RELAY_PORT:-3075}"
WEB_PORT="${WEB_PORT:-8080}"
MOCK_PORT="${MOCK_PORT:-18099}"
LAB_USER="${LAB_USER:-lab}"
LAB_PASS="${LAB_PASS:-labpass}"
LAB_DIR=/opt/pitether

mkdir -p "$PI_CODING_AGENT_DIR/extensions" "$LAB_DIR/workdir" /data

# Fixture the mock LLM's canned `read` tool call targets.
echo "PiTether lab notes: file contents verified." >"$LAB_DIR/workdir/NOTES.md"

# Mock provider for Pi.
cat >"$PI_CODING_AGENT_DIR/models.json" <<EOF
{
  "providers": {
    "mock": {
      "baseUrl": "http://127.0.0.1:${MOCK_PORT}/v1",
      "api": "openai-completions",
      "apiKey": "mock",
      "models": [
        { "id": "mock-chat", "name": "Mock Chat", "reasoning": false,
          "input": ["text"], "contextWindow": 128000, "maxTokens": 4096 }
      ]
    }
  }
}
EOF

# Bridge extension (package.json pi.extensions -> ./src/index.ts).
rm -rf "$PI_CODING_AGENT_DIR/extensions/pitether"
ln -s "$LAB_DIR/bridge" "$PI_CODING_AGENT_DIR/extensions/pitether"

# Identity + user account + bridge config (relay URL inside the container).
pir setup \
  --data-dir /data \
  --username "$LAB_USER" --password "$LAB_PASS" --non-interactive \
  --bind "0.0.0.0:${RELAY_PORT}" \
  --room "${LAB_ROOM:-default}" \
  --bridge-config "$PITETHER_BRIDGE_CONFIG"

# 1. Mock LLM.
MOCK_PORT="$MOCK_PORT" node "$LAB_DIR/mock-llm/server.mjs" &
# 2. Relay.
pir relay run --data-dir /data --bind "0.0.0.0:${RELAY_PORT}" &
# 3. PWA static server.
STATIC_PORT="$WEB_PORT" STATIC_ROOT="$LAB_DIR/client-dist" node "$LAB_DIR/static-server.mjs" &
# 4. Pi with the bridge extension (foreground; container lives and dies with it).
cd "$LAB_DIR/workdir"
exec pi --mode rpc --no-session --model "mock/mock-chat"