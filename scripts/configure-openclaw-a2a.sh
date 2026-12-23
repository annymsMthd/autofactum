#!/usr/bin/env bash
set -euo pipefail

MODE=${1:-prepare}
: "${OPENCLAW_PROFILE:?Set OPENCLAW_PROFILE to the OpenClaw profile hosting the A2A peer}"
PROFILE=$OPENCLAW_PROFILE
AGENT_ID=${AUTOFACUM_OPENCLAW_AGENT_ID:-autofactum-runtime}
MODEL=${AUTOFACUM_OPENCLAW_MODEL:-openai/gpt-5.6-sol}
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
STATE_DIR=${AUTOFACUM_OPENCLAW_STATE_DIR:-$HOME/.config/autofactum/openclaw-a2a}
AGENT_WORKSPACE=${AUTOFACUM_OPENCLAW_WORKSPACE:-$STATE_DIR/workspace}
TOKEN_FILE=$STATE_DIR/token
ENV_FILE=$STATE_DIR/gateway.env
GATEWAY_UNIT=openclaw-gateway-$PROFILE.service
PROXY_SOCKET=autofactum-openclaw-proxy.socket
PROXY_SERVICE=autofactum-openclaw-proxy.service
PROXY_PORT=${AUTOFACUM_OPENCLAW_PROXY_PORT:-18790}

openclaw_profile() {
  openclaw --profile "$PROFILE" "$@"
}

prepare() {
  umask 077
  mkdir -p "$STATE_DIR"
  mkdir -p "$AGENT_WORKSPACE"
  if [[ ! -s $TOKEN_FILE ]]; then
    openssl rand -hex 32 >"$TOKEN_FILE"
  fi
  chmod 600 "$TOKEN_FILE"
  printf 'AUTOFACUM_A2A_TOKEN=%s\n' "$(cat "$TOKEN_FILE")" >"$ENV_FILE"
  chmod 600 "$ENV_FILE"

  if ! openclaw_profile agents list --json | jq -e --arg id "$AGENT_ID" '.[] | select(.id == $id)' >/dev/null; then
    openclaw_profile agents add "$AGENT_ID" \
      --non-interactive \
      --workspace "$AGENT_WORKSPACE" \
      --model "$MODEL" \
      --json >/dev/null
  fi

  patch=$(mktemp)
  trap 'rm -f "$patch"' RETURN
  cat >"$patch" <<JSON
{
  agents: {
    entries: {
      "$AGENT_ID": {
        description: "Restricted reasoning agent for Autofactum A2A workflow nodes",
        workspace: "$AGENT_WORKSPACE",
        model: "$MODEL",
        tools: { profile: "minimal", deny: ["*"] },
        subagents: { allowAgents: [] }
      }
    }
  },
  channels: {
    a2a: {
      enabled: true,
      advertisedUrl: "http://host.docker.internal:$PROXY_PORT",
      exposeAgents: ["$AGENT_ID"],
      peers: {
        autofactum: { token: "\${AUTOFACUM_A2A_TOKEN}" }
      }
    }
  }
}
JSON
  patch_result=$(mktemp)
  trap 'rm -f "$patch" "$patch_result"' RETURN
  if ! openclaw_profile config patch --file "$patch" >"$patch_result" 2>&1; then
    if ! grep -q 'saved but deferred' "$patch_result"; then
      cat "$patch_result" >&2
      exit 1
    fi
  fi
  openclaw_profile plugins enable a2a >/dev/null
  if ! openclaw_profile agents bindings --json | jq -e --arg id "$AGENT_ID" '.[] | select(.agentId == $id and .match.channel == "a2a")' >/dev/null; then
    openclaw_profile agents bind --agent "$AGENT_ID" --bind a2a --json >/dev/null
  fi
  openclaw_profile config validate >/dev/null

  dropin=$HOME/.config/systemd/user/$GATEWAY_UNIT.d
  mkdir -p "$dropin"
  cat >"$dropin/autofactum-a2a.conf" <<UNIT
[Service]
EnvironmentFile=$ENV_FILE
UNIT

  docker_bridge=$(ip -4 -o addr show docker0 | awk '{split($4, address, "/"); print address[1]}')
  if [[ -z $docker_bridge ]]; then
    echo "docker0 has no IPv4 address" >&2
    exit 1
  fi
  unit_dir=$HOME/.config/systemd/user
  mkdir -p "$unit_dir"
  cat >"$unit_dir/$PROXY_SOCKET" <<UNIT
[Unit]
Description=Autofactum Docker-only proxy to OpenClaw A2A

[Socket]
ListenStream=$docker_bridge:$PROXY_PORT
NoDelay=true

[Install]
WantedBy=sockets.target
UNIT
  cat >"$unit_dir/$PROXY_SERVICE" <<UNIT
[Unit]
Description=Autofactum Docker-only proxy to OpenClaw A2A
Requires=$PROXY_SOCKET
After=$GATEWAY_UNIT

[Service]
ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:18789
PrivateTmp=true
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
UNIT
  systemctl --user daemon-reload
  systemctl --user enable --now "$PROXY_SOCKET" >/dev/null
  echo "OpenClaw A2A prepared; restart the Gateway, then run: $0 connect"
}

connect() {
  : "${AUTOFACUM_URL:?Set AUTOFACUM_URL to the Factory Floor base URL}"
  factory_url=${AUTOFACUM_URL%/}
  if [[ ! -s $TOKEN_FILE ]]; then
    echo "A2A token is missing; run: $0 prepare" >&2
    exit 1
  fi
  endpoint="http://host.docker.internal:$PROXY_PORT/a2a/v1"
  payload=$(jq -n \
    --arg endpoint "$endpoint" \
    --arg agent "$AGENT_ID" \
    --rawfile token "$TOKEN_FILE" \
    '{endpoint:$endpoint, agent_id:$agent, token:($token | rtrimstr("\n"))}')
  response=$(curl --fail-with-body --silent \
    -X PUT "$factory_url/v1/model-providers/openclaw" \
    -H 'content-type: application/json' \
    --data-binary "$payload")
  jq -e '.status == "ready" and .provider == "openclaw-a2a"' <<<"$response" >/dev/null
  echo "Autofactum OpenClaw A2A connection is ready"
}

case "$MODE" in
  prepare) prepare ;;
  connect) connect ;;
  *) echo "usage: $0 [prepare|connect]" >&2; exit 2 ;;
esac
