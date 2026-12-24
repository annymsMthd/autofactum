#!/usr/bin/env bash
# Explicit disposable rehearsal only; no production state, credentials or remote calls.
set -euo pipefail
cd "$(dirname "$0")/.."
test_name=artifact_scheduler_same_run_docker_deployment
case "$#:${1:-}" in
  0:) ;;
  1:--litellm-canary) test_name=artifact_scheduler_same_run_real_litellm_docker_deployment ;;
  *) echo "Usage: $0 [--litellm-canary]" >&2; exit 2 ;;
esac
unset REHEARSAL_LITELLM_PORT

: "${AUTOFACTUM_PREFLIGHT_NODE:?absolute trusted local Node distribution required}"
: "${AUTOFACTUM_PREFLIGHT_CACHE:?absolute trusted local npm content cache required}"
: "${AUTOFACUM_EVIDENCE_TESSERACT:?absolute trusted host Tesseract required}"
: "${AUTOFACUM_EVIDENCE_TESSDATA:?absolute trusted host English tessdata directory required}"
[[ $(id -u) != 0 ]]
# The UI build alone does not establish that Node matches the later Docker
# operator's pin. Check before starting Compose, and recheck at dispatch.
python3 -I - "$AUTOFACTUM_PREFLIGHT_NODE" <<'PYTHON'
from pathlib import Path
import runpy
import sys

adapter = runpy.run_path("scripts/preflight-candidate-docker.py")
preflight = adapter["P"]
try:
    policy = preflight["policy"]()
    tool = preflight["pinned_tool"](Path(sys.argv[1]), policy)
    adapter["verify_tool"](tool, policy)
except Exception:
    sys.exit("Docker review setup: pinned disposable Node distribution rejected")
PYTHON
export REHEARSAL_WORKER_RUNTIME="${AUTOFACTUM_REHEARSAL_WORKER_RUNTIME:-autofactum-docker-review-runtime:local}"
docker_host=(docker --host unix:///var/run/docker.sock)
# Fail before starting if a required image is not already present locally.
"${docker_host[@]}" image inspect "$REHEARSAL_WORKER_RUNTIME" debian:bookworm-slim \
  mcr.microsoft.com/playwright@sha256:6446946a1d9fd62d9ae501312a2d76a43ee688542b21622056a372959b65d63d \
  nginx:stable@sha256:0ad9e58f00f6a0d92f8c0a2a32285366a0ee948d9f91aee4a2c965a5516c59d5 \
  postgres:17-alpine@sha256:84962f84a57fd2e6333de040999ad81cb6497e10bbf428579955fec06c5db325 >/dev/null
export REHEARSAL_ROOT
REHEARSAL_ROOT=$(mktemp -d /tmp/autofactum-docker-review.XXXXXXXX)
export COMPOSE_PROJECT_NAME="af-review-${REHEARSAL_ROOT##*.}"
COMPOSE_PROJECT_NAME=${COMPOSE_PROJECT_NAME,,}
export REHEARSAL_UID REHEARSAL_GID REHEARSAL_PASSWORD
REHEARSAL_UID=$(id -u)
REHEARSAL_GID=$(id -g)
REHEARSAL_PASSWORD=$(od -An -N24 -tx1 /dev/urandom | tr -d ' \n')
export REHEARSAL_DOCKERFILE="$PWD/scripts/docker-review-rehearsal/Dockerfile"
unset REHEARSAL_DATABASE REHEARSAL_RUN
compose=(docker --host unix:///var/run/docker.sock compose --env-file /dev/null
  -f scripts/docker-review-rehearsal/compose.yaml --profile review-ui --profile operator-cli)
cleanup() {
  status=$?
  trap - EXIT
  if ! "${compose[@]}" down --volumes --remove-orphans --rmi local; then
    echo "Cleanup uncertain: $COMPOSE_PROJECT_NAME; private files retained at $REHEARSAL_ROOT" >&2
    exit 1
  fi
  project="label=com.docker.compose.project=$COMPOSE_PROJECT_NAME"
  if ! containers=$("${docker_host[@]}" ps -aq --filter "$project") ||
     ! networks=$("${docker_host[@]}" network ls -q --filter "$project") ||
     ! volumes=$("${docker_host[@]}" volume ls -q --filter "$project") ||
     ! images=$("${docker_host[@]}" image ls --format '{{.Repository}}' --filter "reference=$COMPOSE_PROJECT_NAME-*") ||
     [[ -n "$containers$networks$volumes$images" ]]; then
    echo "Cleanup unverified: $COMPOSE_PROJECT_NAME; private files retained at $REHEARSAL_ROOT" >&2
    exit 1
  fi
  # The pinned runner requires manual investigation if its pending marker remains.
  if [[ -e /tmp/autofactum-build-preflight-$REHEARSAL_UID/pending ]]; then
    echo "Docker cleanup uncertain: private files retained at $REHEARSAL_ROOT" >&2
    exit 1
  fi
  rm -rf -- "$REHEARSAL_ROOT"
  test ! -e "$REHEARSAL_ROOT" || exit 1
  echo "Disposable project and private files removed."
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
umask 077
mkdir -p "$REHEARSAL_ROOT"/{images,private,api-root/published,evidence/{intake,published},app-key,pr,tls,browser,peers,decision,reviewer}
install -m 0600 scripts/docker-review-rehearsal/nginx.conf "$REHEARSAL_ROOT/tls/nginx.conf"
# Private CA and keys are created only in the disposable root, not the
# system trust store or the image build context.
openssl genrsa -out "$REHEARSAL_ROOT/app-key/github-app.pem" 2048 2>/dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=Disposable-review-CA \
  -addext basicConstraints=critical,CA:TRUE \
  -keyout "$REHEARSAL_ROOT/ca.key" -out "$REHEARSAL_ROOT/ca.crt" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj /CN=127.0.0.1 \
  -keyout "$REHEARSAL_ROOT/tls/server.key" -out "$REHEARSAL_ROOT/server.csr" 2>/dev/null
printf '%s\n' 'subjectAltName=IP:127.0.0.1,DNS:ingress' 'extendedKeyUsage=serverAuth' > "$REHEARSAL_ROOT/server.ext"
openssl x509 -req -days 1 -in "$REHEARSAL_ROOT/server.csr" \
  -CA "$REHEARSAL_ROOT/ca.crt" -CAkey "$REHEARSAL_ROOT/ca.key" -CAcreateserial \
  -extfile "$REHEARSAL_ROOT/server.ext" -out "$REHEARSAL_ROOT/tls/server.crt" 2>/dev/null
install -m 0600 "$REHEARSAL_ROOT/ca.crt" "$REHEARSAL_ROOT/tls/ca.crt"
reviewer="$REHEARSAL_ROOT/reviewer"
printf '%s\n' 'extendedKeyUsage=clientAuth' > "$reviewer/client.ext"
for identity in reviewer ungranted rogue; do
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=Disposable-reviewer \
    -keyout "$reviewer/$identity.key" -out "$reviewer/$identity.csr" 2>/dev/null
  ca=(-CA "$REHEARSAL_ROOT/ca.crt" -CAkey "$REHEARSAL_ROOT/ca.key")
  serial=02
  case "$identity" in
    ungranted) serial=03 ;;
    rogue) ca=(-signkey "$reviewer/$identity.key") ;;
  esac
  openssl x509 -req -days 1 -in "$reviewer/$identity.csr" "${ca[@]}" -set_serial "0x$serial" \
    -extfile "$reviewer/client.ext" -out "$reviewer/$identity.crt" 2>/dev/null
done
rm -f -- "$REHEARSAL_ROOT/ca.key"
install -m 0600 scripts/docker-review-rehearsal/{check-browser.sh,verify-browser.mjs} "$REHEARSAL_ROOT/browser/"
python3 scripts/docker-review-rehearsal/browser-trust.py "$REHEARSAL_ROOT/ca.crt" "$REHEARSAL_ROOT/browser/nssdb"
# Build trusted checkout sources in a disposable directory with only cached dependencies.
ui="$REHEARSAL_ROOT/ui-source"
mkdir -p "$ui" "$REHEARSAL_ROOT/npm/_cacache"
cp -R frontend/{src,index.html,package.json,package-lock.json,tsconfig*.json,vite.config.ts} "$ui/"
python3 - "$ui/package-lock.json" "$AUTOFACTUM_PREFLIGHT_CACHE" "$REHEARSAL_ROOT/npm/_cacache" <<'PYTHON'
import hashlib
from pathlib import Path
import runpy
import sys

lock, seed, target = map(Path, sys.argv[1:])
data = lock.read_bytes()
preflight = runpy.run_path("scripts/preflight-build.py")
preflight["scoped_cache"](data, seed, target, {"trial_lockfile_sha256": hashlib.sha256(data).hexdigest()})
PYTHON
(
  cd "$ui"
  export PATH="$AUTOFACTUM_PREFLIGHT_NODE/bin:/usr/bin:/bin"
  export HOME="$REHEARSAL_ROOT/private" NPM_CONFIG_CACHE="$REHEARSAL_ROOT/npm"
  export NPM_CONFIG_USERCONFIG="$HOME/user.npmrc" NPM_CONFIG_GLOBALCONFIG="$HOME/global.npmrc"
  : >"$NPM_CONFIG_USERCONFIG"
  : >"$NPM_CONFIG_GLOBALCONFIG"
  npm ci --offline --ignore-scripts --no-audit --no-fund
  npm run build
)
chmod -R a+rX "$ui/dist"
mv "$ui/dist" "$REHEARSAL_ROOT/images/ui"
cargo build --locked --offline -p autofactum-worker -p autofactum-api --features autofactum-api/docker-review-rehearsal,autofactum-worker/docker-review-rehearsal
for binary in autofactum-{worker,api}; do
  install -m 0755 "target/debug/$binary" "$REHEARSAL_ROOT/images/$binary"
  strip "$REHEARSAL_ROOT/images/$binary"
done
"${compose[@]}" build api worker
"${compose[@]}" up -d --pull never --wait --wait-timeout 60 postgres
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
  "$test_name" -- --ignored --nocapture
