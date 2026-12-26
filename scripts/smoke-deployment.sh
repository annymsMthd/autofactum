#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
PROJECT=${COMPOSE_PROJECT_NAME:-autofactum-smoke}
PORT=${AUTOFACUM_SMOKE_PORT:-18081}
TMP=$(mktemp -d)
ENV_FILE="$TMP/smoke.env"
BACKUP="$TMP/smoke.dump"

cleanup() {
  docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" -p "$PROJECT" down --volumes --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$TMP"
}
trap cleanup EXIT

cat >"$ENV_FILE" <<EOF
POSTGRES_PASSWORD=smoke-only-password
AUTOFACUM_BIND=127.0.0.1:$PORT
AUTOFACUM_IMAGE_TAG=smoke-candidate
EOF

export COMPOSE_PROJECT_NAME="$PROJECT"
export AUTOFACUM_ENV_FILE="$ENV_FILE"

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" build
# Only this disposable database is authorized for the explicit migration.
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" up -d --wait --wait-timeout 120 postgres
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" run --rm --no-deps \
  --entrypoint /usr/local/bin/autofactum-migrate api --apply
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" up -d --wait --wait-timeout 120

curl --fail --silent "http://127.0.0.1:$PORT/ready" | jq -e '(.status == "ready") and (.github.status == "not_configured") and (.github_merge.status == "not_configured") and (.openclaw.status == "not_configured") and (.model_provider.status == "not_configured") and (.automation.status == "not_configured") and (.discord.status == "not_configured")' >/dev/null
curl --fail --silent "http://127.0.0.1:$PORT/v1/discord/connections" | jq -e '.connections == []' >/dev/null

RUNNER_CONTAINER=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" ps --quiet script-runner)
RUNNER_PORT_BINDINGS=$(docker inspect "$RUNNER_CONTAINER" --format '{{json .HostConfig.PortBindings}}')
if [[ $RUNNER_PORT_BINDINGS != "{}" && $RUNNER_PORT_BINDINGS != "null" ]]; then
  echo "Script runner unexpectedly has a published host port: $RUNNER_PORT_BINDINGS" >&2
  exit 1
fi
RUNNER_NETWORKS=$(docker inspect "$RUNNER_CONTAINER" --format '{{range $name, $_ := .NetworkSettings.Networks}}{{$name}} {{end}}')
test "$(wc -w <<<"$RUNNER_NETWORKS")" -eq 1

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T script-runner \
  sh -c 'test ! -r /var/lib/autofactum/secrets/github-app.pem && test ! -r /var/lib/autofactum/secrets/github-merge-app.pem && test ! -r /var/lib/autofactum/secrets/openclaw-a2a-token && test ! -r /var/lib/autofactum/secrets/discord-production-bot-token'
RUNNER_RESULT=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T worker \
  curl --fail --silent --show-error -H 'content-type: application/json' \
  --data '{"machine":"script.python","script":"import json,sys; print(json.dumps({\"echo\": json.load(sys.stdin)[\"value\"]}))","input":{"value":"isolated"},"timeout_seconds":10}' \
  http://script-runner:4000/execute)
test "$(jq -r '.output.echo' <<<"$RUNNER_RESULT")" = "isolated"
if docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T script-runner \
  curl --fail --silent --max-time 3 https://api.github.com >/dev/null 2>&1; then
  echo "Script runner unexpectedly reached the public network" >&2
  exit 1
fi

POSTGRES_CONTAINER=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" ps --quiet postgres)
PORT_BINDINGS=$(docker inspect "$POSTGRES_CONTAINER" --format '{{json .HostConfig.PortBindings}}')
if [[ $PORT_BINDINGS != "{}" && $PORT_BINDINGS != "null" ]]; then
  echo "PostgreSQL unexpectedly has a published host port: $PORT_BINDINGS" >&2
  exit 1
fi

MIGRATIONS=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  psql --username autofactum --dbname autofactum --tuples-only --no-align \
  --command 'SELECT count(*) FROM _sqlx_migrations WHERE success')
test "$MIGRATIONS" -ge 19

FACTORY_FLOOR=$(curl --fail --silent "http://127.0.0.1:$PORT/")
ASSET_PATH=$(sed -n 's/.*src="\(\/assets\/[^"]*\)".*/\1/p' <<<"$FACTORY_FLOOR")
test -n "$ASSET_PATH"
FACTORY_ASSET=$(curl --fail --silent "http://127.0.0.1:$PORT$ASSET_PATH")
grep -q 'Create merge App' <<<"$FACTORY_ASSET"
if grep -q 'Private key PEM' <<<"$FACTORY_ASSET"; then
  echo "Factory Floor unexpectedly exposes merge private-key entry" >&2
  exit 1
fi
for route in operations automation integrations discord; do
  DIRECT_ROUTE=$(curl --fail --silent "http://127.0.0.1:$PORT/$route")
  test "$DIRECT_ROUTE" = "$FACTORY_FLOOR"
done
curl --fail --silent "http://127.0.0.1:$PORT/health" | jq -e '.status == "ok"' >/dev/null
test "$(curl --silent --output /dev/null --write-out '%{http_code}' "http://127.0.0.1:$PORT/v1/not-a-route")" = "404"
test "$(curl --silent --output /dev/null --write-out '%{http_code}' "http://127.0.0.1:$PORT/assets/missing.js")" = "404"
API_CONTAINER=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" ps --quiet api)
docker exec "$API_CONTAINER" sh -c 'test -f /opt/autofactum/ui/index.html && test ! -d /opt/autofactum/ui/node_modules && ! command -v node && ! command -v npm'

# Seed a synthetic service-owned Discord connection without contacting Discord.
# The protected file and database fingerprint must agree for readiness.
docker exec "$API_CONTAINER" sh -c 'umask 077; printf smoke-token > /var/lib/autofactum/secrets/discord-production-bot-token'
DISCORD_TOKEN_SHA=$(printf smoke-token | sha256sum | cut -d' ' -f1)
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  psql --username autofactum --dbname autofactum --command \
  "INSERT INTO discord_connection_lifecycle (connection_id, status) VALUES ('production', 'ready');
   INSERT INTO discord_connections (id, application_id, public_key, bot_token_sha256)
   VALUES ('production', '123', decode(repeat('01', 32), 'hex'), decode('$DISCORD_TOKEN_SHA', 'hex'));
   INSERT INTO discord_connection_destinations (connection_id, guild_id, channel_id, thread_id)
   VALUES ('production', '456', '789', '');
   INSERT INTO automation_settings
     (singleton, target_repository, workflow_repository, workflow_path, workflow_ref,
      approval_connection_id, approval_guild_id, approval_channel_id, approval_thread_id)
   VALUES (true, 'example/project', 'example/workflows', 'workflows/issue-to-pr.yaml', 'main',
           'production', '456', '789', NULL);"
curl --fail --silent "http://127.0.0.1:$PORT/v1/automation/settings" | jq -e \
  '.approval_scope == {"connection":"production","guild_id":"456","channel_id":"789"}' >/dev/null

LINE_REQUEST=$(jq -n --slurpfile definition "$ROOT/examples/epic-delivery-production-line.json" '{definition: $definition[0]}')
LINE=$(curl --fail --silent --show-error -H 'content-type: application/json' \
  --data "$LINE_REQUEST" "http://127.0.0.1:$PORT/v1/production-lines")
LINE_ID=$(jq -r '.id' <<<"$LINE")
test "$(jq -r '.draft_revision' <<<"$LINE")" = "1"
VERSION=$(curl --fail --silent --show-error -H 'content-type: application/json' \
  --data '{"expectedRevision":1}' \
  "http://127.0.0.1:$PORT/v1/production-lines/$LINE_ID/publish")
test "$(jq -r '.version' <<<"$VERSION")" = "1"
test "$(jq -r '.content_sha256 | length' <<<"$VERSION")" = "64"

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  psql --username autofactum --dbname autofactum --command \
  "CREATE TABLE deployment_smoke (value text NOT NULL); INSERT INTO deployment_smoke VALUES ('preserved');"

"$ROOT/scripts/backup.sh" "$BACKUP"
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  psql --username autofactum --dbname autofactum --command \
  "DROP TABLE deployment_smoke;
   UPDATE production_line_drafts SET revision = 99 WHERE line_id = '$LINE_ID';
   UPDATE automation_settings SET approval_channel_id = '999' WHERE singleton = true;"
"$ROOT/scripts/restore.sh" "$BACKUP" --force

RESTORED=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  psql --username autofactum --dbname autofactum --tuples-only --no-align \
  --command 'SELECT value FROM deployment_smoke')
test "$RESTORED" = "preserved"
RESTORED_LINE=$(curl --fail --silent "http://127.0.0.1:$PORT/v1/production-lines/$LINE_ID")
test "$(jq -r '.draft_revision' <<<"$RESTORED_LINE")" = "1"
test "$(curl --fail --silent "http://127.0.0.1:$PORT/v1/production-lines/$LINE_ID/versions/1" | jq -r '.content_sha256 | length')" = "64"
curl --fail --silent "http://127.0.0.1:$PORT/v1/automation/settings" | jq -e \
  '.approval_scope == {"connection":"production","guild_id":"456","channel_id":"789"}' >/dev/null

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" restart api worker script-runner
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" up -d --wait --wait-timeout 120
curl --fail --silent "http://127.0.0.1:$PORT/ready" | jq -e '(.status == "ready") and (.github.status == "not_configured") and (.github_workflow_source.status == "not_configured") and (.github_merge.status == "not_configured") and (.openclaw.status == "not_configured") and (.model_provider.status == "not_configured") and (.automation.status == "not_ready") and (.discord.status == "ready")' >/dev/null
WORKER_CONTAINER=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" ps --quiet worker)
sleep 2
test "$(docker inspect "$WORKER_CONTAINER" --format '{{.State.Running}} {{.RestartCount}}')" = "true 0"
curl --fail --silent "http://127.0.0.1:$PORT/v1/discord/connections" | jq -e '.connections[0].id == "production" and .connections[0].status == "ready"' >/dev/null
curl --fail --silent "http://127.0.0.1:$PORT/v1/production-lines/$LINE_ID/versions" | jq -e '.versions | length == 1' >/dev/null

# Exercise the documented image-tag rollback mechanism without changing data.
sed -i 's/AUTOFACUM_IMAGE_TAG=smoke-candidate/AUTOFACUM_IMAGE_TAG=smoke-known-good/' "$ENV_FILE"
docker tag autofactum-api:smoke-candidate autofactum-api:smoke-known-good
docker tag autofactum-worker:smoke-candidate autofactum-worker:smoke-known-good
docker tag autofactum-script-runner:smoke-candidate autofactum-script-runner:smoke-known-good
docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" up -d --no-build --wait --wait-timeout 120
curl --fail --silent "http://127.0.0.1:$PORT/ready" | jq -e '(.status == "ready") and (.github.status == "not_configured") and (.github_workflow_source.status == "not_configured") and (.github_merge.status == "not_configured") and (.openclaw.status == "not_configured") and (.model_provider.status == "not_configured") and (.automation.status == "not_ready") and (.discord.status == "ready")' >/dev/null
WORKER_CONTAINER=$(docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" ps --quiet worker)
sleep 2
test "$(docker inspect "$WORKER_CONTAINER" --format '{{.State.Running}} {{.RestartCount}}')" = "true 0"
curl --fail --silent "http://127.0.0.1:$PORT/v1/automation/settings" | jq -e '.approval_scope.channel_id == "789"' >/dev/null
curl --fail --silent "http://127.0.0.1:$PORT/v1/production-lines/$LINE_ID/versions/1" | jq -e '.version == 1 and (.content_sha256 | length == 64)' >/dev/null

echo "deployment smoke test passed"
