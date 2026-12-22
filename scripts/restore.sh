#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ENV_FILE=${AUTOFACUM_ENV_FILE:-"$ROOT/.env"}

if [[ ${2:-} != "--force" || ! -f ${1:-} ]]; then
  echo "usage: $0 BACKUP.dump --force" >&2
  exit 64
fi

BACKUP=$1

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" stop api worker
if ! docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  pg_restore --username autofactum --dbname autofactum \
  --clean --if-exists --no-owner --no-privileges --exit-on-error <"$BACKUP"; then
  echo "restore failed; API and worker remain stopped for inspection" >&2
  exit 1
fi

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" up -d --wait api worker
echo "restore complete"
