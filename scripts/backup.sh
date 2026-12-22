#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ENV_FILE=${AUTOFACUM_ENV_FILE:-"$ROOT/.env"}
OUTPUT=${1:-"$ROOT/backups/autofactum-$(date -u +%Y%m%dT%H%M%SZ).dump"}

mkdir -p "$(dirname "$OUTPUT")"
umask 077

docker compose --project-directory "$ROOT" --env-file "$ENV_FILE" exec -T postgres \
  pg_dump --username autofactum --dbname autofactum --format=custom >"$OUTPUT"

echo "$OUTPUT"
