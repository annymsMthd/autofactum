#!/usr/bin/env bash
# Explicit disposable rehearsal only; no production state, credentials or remote calls.
set -euo pipefail
cd "$(dirname "$0")/.."
: "${AUTOFACTUM_PREFLIGHT_NODE:?absolute trusted local Node distribution required}"
: "${AUTOFACTUM_PREFLIGHT_CACHE:?absolute trusted local npm content cache required}"
: "${AUTOFACUM_EVIDENCE_TESSERACT:?absolute trusted host Tesseract required}"
: "${AUTOFACUM_EVIDENCE_TESSDATA:?absolute trusted host English tessdata directory required}"
[[ $(id -u) != 0 ]]
export REHEARSAL_ROOT
REHEARSAL_ROOT=$(mktemp -d /tmp/autofactum-docker-review.XXXXXXXX)
export COMPOSE_PROJECT_NAME="af-review-${REHEARSAL_ROOT##*.}"
COMPOSE_PROJECT_NAME=${COMPOSE_PROJECT_NAME,,}
export REHEARSAL_UID REHEARSAL_GID REHEARSAL_PASSWORD
REHEARSAL_UID=$(id -u)
REHEARSAL_GID=$(id -g)
REHEARSAL_PASSWORD=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
export REHEARSAL_DOCKERFILE="$PWD/scripts/docker-review-rehearsal/Dockerfile"
unset REHEARSAL_DATABASE
compose=(docker --host unix:///var/run/docker.sock compose --env-file /dev/null
  -f scripts/docker-review-rehearsal/compose.yaml)
cleanup() {
  status=$?
  trap - EXIT
  if ! "${compose[@]}" down --volumes --remove-orphans --rmi local; then
    echo "Cleanup uncertain: $COMPOSE_PROJECT_NAME; private files retained at $REHEARSAL_ROOT" >&2
    exit 1
  fi
  # The pinned runner requires manual investigation if its pending marker remains.
  if [[ -e /tmp/autofactum-build-preflight-$REHEARSAL_UID/pending ]]; then
    echo "Docker cleanup uncertain: private files retained at $REHEARSAL_ROOT" >&2
    exit 1
  fi
  rm -rf -- "$REHEARSAL_ROOT"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
umask 077
mkdir -p "$REHEARSAL_ROOT"/{images,private,api-root/published,evidence/{intake,published}}
cargo build --locked --offline -p autofactum-worker -p autofactum-api
for binary in autofactum-{worker,api}; do
  install -m 0755 "target/debug/$binary" "$REHEARSAL_ROOT/images/$binary"
  strip "$REHEARSAL_ROOT/images/$binary"
done
"${compose[@]}" build api worker
"${compose[@]}" up -d --wait --wait-timeout 60 postgres
"${compose[@]}" run --rm -T --no-deps --entrypoint /bin/sh worker -es < scripts/docker-review-rehearsal/check-runtime.sh
"${compose[@]}" run --rm -T --no-deps --entrypoint /bin/sh worker -ec '
  git --version
  tesseract --list-langs | grep -Fx eng
  test -w "$AUTOFACUM_CANDIDATE_EVIDENCE_ROOT/intake"
  test -w "$AUTOFACUM_CANDIDATE_EVIDENCE_ROOT/published"
'
addr=$("${compose[@]}" port postgres 5432)
[[ $addr == 127.0.0.1:* ]]
export DATABASE_URL="postgresql://postgres:$REHEARSAL_PASSWORD@$addr/postgres"
export TMPDIR="$REHEARSAL_ROOT/private"
export AUTOFACTUM_TEST_WORKER_BINARY="$REHEARSAL_ROOT/images/autofactum-worker"
export AUTOFACTUM_DOCKER_REHEARSAL_DRIVER="$PWD/scripts/docker-review-rehearsal/driver.sh"
timeout --kill-after=20s 15m cargo test --locked --offline -p autofactum-worker --lib \
  artifact_scheduler_same_run_docker_deployment -- --ignored --nocapture
