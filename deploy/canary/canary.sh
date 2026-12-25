#!/usr/bin/env bash
set -Eeuo pipefail
umask 077
case ${1:-rehearse} in rehearse|serve|rehearse-decisions) mode=${1:-rehearse} ;; *) echo "Usage: $0 [rehearse|serve|rehearse-decisions]" >&2; exit 2 ;; esac
[[ $# -le 1 && $EUID -ne 0 ]] || exit 2
export CANARY_DIR
CANARY_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$CANARY_DIR/../.."
# This canary runs on the approved local Linux daemon, never on a configured remote context.
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_TLS_VERIFY DOCKER_CERT_PATH
unset COMPOSE_FILE COMPOSE_PROJECT_NAME COMPOSE_PROFILES COMPOSE_ENV_FILES COMPOSE_BAKE
export COMPOSE_DISABLE_ENV_FILE=1
docker() { command docker --host unix:///var/run/docker.sock "$@"; }
export CANARY_UID=$UID CANARY_GID
CANARY_GID=$(id -g)
export CANARY_POSTGRES=postgres:17-alpine@sha256:84962f84a57fd2e6333de040999ad81cb6497e10bbf428579955fec06c5db325
export CANARY_NGINX=nginx:stable@sha256:0ad9e58f00f6a0d92f8c0a2a32285366a0ee948d9f91aee4a2c965a5516c59d5
export CANARY_API_RUNTIME=debian:bookworm-slim
expected_api=sha256:362aa3ebc3336239c844bb33a137240ce164844f65d8eb37d07be8a4e5618482
export CANARY_WORKER_RUNTIME=${CANARY_WORKER_RUNTIME:-autofactum-issue80-ocr-smoke:local}
expected_worker=${CANARY_WORKER_RUNTIME_ID:-sha256:753f4ef3ee684e428b1521e9c82de16e6179af2d594be3a7e82fb2d3366b136e}
[[ $(docker info --format '{{.OSType}}/{{.CgroupVersion}}') == linux/2 ]] || { echo "Local Linux cgroup v2 Docker required" >&2; exit 1; }
version=$(docker version --format '{{.Server.Version}}')
[[ ${version%%.*} =~ ^[0-9]+$ && ${version%%.*} -ge 28 ]] || { echo 'Docker Engine 28+ required' >&2; exit 1; }
for image in "$CANARY_POSTGRES" "$CANARY_NGINX"; do docker image inspect "$image" >/dev/null; done
[[ $(docker image inspect "$CANARY_API_RUNTIME" --format '{{.Id}}') == "$expected_api" ]] || { echo "Unexpected or unavailable API runtime image" >&2; exit 1; }
if [[ $mode != rehearse-decisions ]]; then
    [[ $(docker image inspect "$CANARY_WORKER_RUNTIME" --format '{{.Id}}') == "$expected_worker" ]] || { echo "Unexpected or unavailable OCR runtime image" >&2; exit 1; }
fi
# FROM tags are local preparation inputs; do not change them during the build.
export CANARY_ROOT CANARY_PROJECT CANARY_DB_PASSWORD
CANARY_ROOT=$(mktemp -d /tmp/autofactum-canary.XXXXXXXX)
CANARY_PROJECT="autofactum-canary-${CANARY_ROOT##*.}"
CANARY_PROJECT=${CANARY_PROJECT,,}
compose_args=(-f "$CANARY_DIR/compose.yaml")
if [[ $mode == rehearse-decisions ]]; then
    compose_args+=(-f "$CANARY_DIR/decisions.compose.yaml")
else
    compose_args+=(--profile worker)
fi
compose() {
    docker compose --project-name "$CANARY_PROJECT" --env-file /dev/null "${compose_args[@]}" "$@"
}
resources() {
    local kind
    docker container ls -aq --filter "label=com.docker.compose.project=$CANARY_PROJECT" || return 1
    docker image ls -aq --filter "label=com.docker.compose.project=$CANARY_PROJECT" || return 1
    for kind in network volume; do
        docker "$kind" ls -q --filter "label=com.docker.compose.project=$CANARY_PROJECT" || return 1
    done
}
claimed=0
cleanup() {
    local result=$? remaining
    trap - EXIT
    if (( claimed )); then
        if ! compose down --volumes --timeout 10 --rmi local ||
           ! remaining=$(resources) || [[ -n $remaining ]] ||
           docker image inspect "$CANARY_PROJECT-api:local" >/dev/null 2>&1 ||
           docker image inspect "$CANARY_PROJECT-worker:local" >/dev/null 2>&1; then
            # Compose may leave explicitly tagged images under --rmi local.
            docker image rm "$CANARY_PROJECT-api:local" "$CANARY_PROJECT-worker:local" >/dev/null 2>&1 || true
            if ! remaining=$(resources) || [[ -n $remaining ]] ||
               docker image inspect "$CANARY_PROJECT-api:local" >/dev/null 2>&1 ||
               docker image inspect "$CANARY_PROJECT-worker:local" >/dev/null 2>&1; then
                echo "Cleanup unconfirmed: project=$CANARY_PROJECT scratch=$CANARY_ROOT" >&2
                exit 1
            fi
        fi
    fi
    rm -rf -- "$CANARY_ROOT"
    echo "Removed project=$CANARY_PROJECT and private scratch"
    exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'echo "Canary check failed at ${BASH_SOURCE[0]}:$LINENO" >&2' ERR
CANARY_DB_PASSWORD=$(openssl rand -hex 24)
remaining=$(resources)
[[ -z $remaining ]]
for suffix in api worker; do
    if docker image inspect "$CANARY_PROJECT-$suffix:local" >/dev/null 2>&1; then exit 1; fi
done
claimed=1
echo "Starting disposable project=$CANARY_PROJECT scratch=$CANARY_ROOT"

mkdir "$CANARY_ROOT"/{build,reviewer,server}
tls="$CANARY_ROOT"
openssl req -x509 -newkey rsa:2048 -noenc -days 1 -subj /CN=Autofactum-disposable-canary-CA \
    -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign \
    -keyout "$tls/ca.key" -out "$tls/server/ca.crt" 2>/dev/null
issue() {
    local directory=$1 name=$2 principal=$3 serial=$4 usage=$5
    openssl req -new -newkey rsa:2048 -noenc -subj "/CN=$principal" \
        -keyout "$tls/$directory/$name.key" -out "$tls/request.csr" 2>/dev/null
    printf '%s\n' 'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \
        "extendedKeyUsage=$usage" 'subjectAltName=IP:127.0.0.1' > "$tls/leaf.ext"
    openssl x509 -req -days 1 -in "$tls/request.csr" -CA "$tls/server/ca.crt" \
        -CAkey "$tls/ca.key" -set_serial "$serial" -extfile "$tls/leaf.ext" \
        -out "$tls/$directory/$name.crt" 2>/dev/null
}
issue server server 127.0.0.1 1 serverAuth
issue reviewer reviewer canary-reviewer 2 clientAuth
if [[ $mode == rehearse-decisions ]]; then
    # A trusted issuer and matching CN are not sufficient without serial 02.
    issue reviewer ungranted canary-reviewer 3 clientAuth
fi
cp "$tls/server/ca.crt" "$tls/reviewer/ca.crt"
rm -- "$tls/ca.key" "$tls/leaf.ext" "$tls/request.csr"
if [[ $mode != serve ]]; then
    # Same CN/serial, untrusted issuer: must not impersonate the reviewer.
    openssl req -x509 -newkey rsa:2048 -noenc -days 1 -set_serial 2 -subj /CN=canary-reviewer \
        -keyout "$tls/reviewer/rogue.key" -out "$tls/reviewer/rogue.crt" 2>/dev/null
fi

# Avoid a concurrent fixture build replacing the root target/debug binaries.
export CARGO_TARGET_DIR=${CANARY_CARGO_TARGET_DIR:-"$CANARY_ROOT/target"}
packages=(-p autofactum-api)
services=(api)
features=()
if [[ $mode == rehearse-decisions ]]; then
    features=(--features autofactum-api/canary-review-decisions)
else
    packages+=(-p autofactum-worker)
    services+=(worker)
fi
cargo build --locked --offline --no-default-features "${packages[@]}" "${features[@]}"
for service in "${services[@]}"; do
    binary="autofactum-$service"
    install -m 0755 "$CARGO_TARGET_DIR/debug/$binary" "$tls/build/$binary"
    strip "$tls/build/$binary"
done
install -m 0755 "$CARGO_TARGET_DIR/debug/autofactum-migrate" "$tls/build/autofactum-migrate"
strip "$tls/build/autofactum-migrate"
if [[ $mode != rehearse-decisions ]]; then
    install -m 0755 "${CANARY_GIT:-/usr/bin/git}" "$tls/build/git"
fi
compose build --pull=false "${services[@]}"
compose up --no-build --pull never --wait --wait-timeout 90 -d postgres
compose run --rm --no-deps --entrypoint /usr/local/bin/autofactum-migrate api --apply
if ! compose up --no-build --pull never --wait --wait-timeout 90 -d; then
    compose logs --no-color --tail 10 state-init "${services[@]}" >&2 || true
    exit 1
fi
address=$(compose port ingress 8443)
[[ $address =~ ^127\.0\.0\.1:[0-9]+$ ]]
curl_review() {
    curl -q --noproxy '*' --max-time 12 --silent --show-error \
        --cacert "$tls/reviewer/ca.crt" --cert "$tls/reviewer/reviewer.crt" --key "$tls/reviewer/reviewer.key" "$@"
}
url="https://$address"
for ((attempt=0; attempt<40; attempt++)); do
    if curl_review --fail "$url/ready" >/dev/null 2>&1; then break; fi
    sleep 1
done
curl_review --fail "$url/ready" >/dev/null
if [[ $mode == serve ]]; then
    printf 'Read-only reviewer endpoint: %s\nReviewer material (local, private): %s\nCtrl-C to tear down.\n' "$url" "$tls/reviewer"
    while sleep 1; do :; done
elif [[ $mode == rehearse-decisions ]]; then
    source "$CANARY_DIR/rehearse-decisions.sh"
else
    export CANARY_URL=$url
    source "$CANARY_DIR/rehearse.sh"
fi
