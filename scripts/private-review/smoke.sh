#!/usr/bin/env bash
# Disposable fixtures only. Never pull an image or call a remote service.
set -euo pipefail
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
image=${NGINX_IMAGE:-nginx:stable}
image_id=$(docker image inspect --format '{{.Id}}' "$image")
umask 077
tmp=$(mktemp -d)
container=
stub=
cleanup() {
    local status=$?
    trap - EXIT
    if [[ -n "$container" ]]; then
        if (( status != 0 )); then docker logs "$container" >&2 || true; fi
        docker rm -f "$container" >/dev/null || status=1
    fi
    if [[ -n "$stub" ]]; then
        kill "$stub" 2>/dev/null || true
        wait "$stub" 2>/dev/null || true
    fi
    rm -rf -- "$tmp"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir "$tmp/tls" "$tmp/decision"
make_ca() {
    openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=$1" \
        -addext 'basicConstraints=critical,CA:TRUE,pathlen:0' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -keyout "$tmp/$1.key" -out "$tmp/$1.crt" 2>/dev/null
}
make_client() {
    openssl req -new -newkey rsa:2048 -nodes -subj "/CN=$1" \
        -keyout "$tmp/$1.key" -out "$tmp/$1.csr" 2>/dev/null
    openssl x509 -req -in "$tmp/$1.csr" -CA "$tmp/$2.crt" -CAkey "$tmp/$2.key" \
        -set_serial 0xABCDEF -days 1 -extfile "$tmp/client.ext" \
        -out "$tmp/$1.crt" 2>/dev/null
}
printf 'basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth\n' > "$tmp/client.ext"
make_ca dedicated-review-ca
make_ca rogue-ca
make_client valid dedicated-review-ca
make_client rogue rogue-ca # same serial, but not issued by the trusted CA
cp "$tmp/dedicated-review-ca.crt" "$tmp/tls/client-ca.crt"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=localhost \
    -addext 'subjectAltName=DNS:localhost' -addext 'extendedKeyUsage=serverAuth' \
    -keyout "$tmp/tls/server.key" -out "$tmp/tls/server.crt" 2>/dev/null

(cd "$tmp"; exec python3 "$here/stub.py" decision/review.sock requests.jsonl) &
stub=$!
for _ in {1..50}; do
    [[ -S "$tmp/decision/review.sock" && $(stat -c '%a' "$tmp/decision/review.sock") == 600 ]] && break
    sleep 0.1
done
[[ -S "$tmp/decision/review.sock" && $(stat -c '%a' "$tmp/decision/review.sock") == 600 ]]

# Keep even the selected image local. Mount only the template and fixtures.
container=$(docker run --detach --pull=never --read-only \
    --user "$(id -u):$(id -g)" --cap-drop ALL --security-opt no-new-privileges \
    --tmpfs /tmp:rw,noexec,nosuid,nodev,size=16m --publish 127.0.0.1::8443 \
    --mount "type=bind,src=$here/nginx.conf,dst=/etc/nginx/nginx.conf,readonly" \
    --mount "type=bind,src=$tmp/tls,dst=/etc/private-review,readonly" \
    --mount "type=bind,src=$tmp/decision,dst=/decision,readonly" \
    --entrypoint nginx "$image_id" -g 'daemon off;')
address=$(docker port "$container" 8443/tcp)
port=${address#127.0.0.1:}
[[ "$port" =~ ^[0-9]+$ ]]
url=https://localhost:$port

http() {
    curl -q --silent --show-error --noproxy '*' --max-time 5 --path-as-is \
        --resolve "localhost:$port:127.0.0.1" --cacert "$tmp/tls/server.crt" "$@"
}

status=
for _ in {1..50}; do
    status=$(http --output /dev/null --write-out '%{http_code}' "$url/" 2>/dev/null) && break
    sleep 0.1
done
[[ "$status" == 400 ]]

assert_status() {
    local expected=$1 label=$2 result
    shift 2
    result=$(http --output "$tmp/response" --write-out '%{http_code}' "$@")
    if [[ "$result" != "$expected" ]]; then
        printf 'FAIL: %s (expected %s, got %s)\n' "$label" "$expected" "$result" >&2
        return 1
    fi
    printf 'PASS: %s\n' "$label"
}

valid=(--cert "$tmp/valid.crt" --key "$tmp/valid.key")
rogue=(--cert "$tmp/rogue.crt" --key "$tmp/rogue.key")
pr=/v1/runs/01234567-89ab-cdef-0123-456789abcdef/approvals/pr
digest=$(printf 'a%.0s' {1..64})
review=$pr/review/$digest
spoof=(-H 'X-Review-Certificate: DEADBEEF' -H 'x-review-certificate: 01'
    -H 'X-Canary-Principal: canary-reviewer' -H 'X-Forwarded-User: spoofed'
    -H 'X-HTTP-Method-Override: DELETE' -H 'Authorization: Bearer spoofed')

assert_status 400 'missing certificate' "$url$review"
assert_status 400 'missing certificate, even with a spoofed serial' \
    -H 'X-Review-Certificate: ABCDEF' "$url$review"
assert_status 400 'rogue CA with the same client serial' "${rogue[@]}" "$url$review"
assert_status 404 'unrelated path' "${valid[@]}" "$url/health"
assert_status 404 'GET decision route' "${valid[@]}" "$url$pr"
assert_status 404 'POST review route' "${valid[@]}" --data '{}' "$url$review"
assert_status 404 'HEAD review route' "${valid[@]}" --head "$url$review"
assert_status 404 'query string' "${valid[@]}" "$url$review?spoof=1"
assert_status 404 'percent-encoded path alias' "${valid[@]}" "$url$pr/%72eview/$digest"
assert_status 404 'noncanonical UUID' "${valid[@]}" "$url${review/01234567-89ab/0123456-789ab}"
assert_status 404 'uppercase digest' "${valid[@]}" "$url$pr/review/${digest^^}"
assert_status 404 'short digest' "${valid[@]}" "$url$pr/review/${digest:1}"
[[ ! -s "$tmp/requests.jsonl" ]]

assert_status 200 'valid GET' "${valid[@]}" "$url$review"
assert_status 200 'valid GET with spoofed identity headers' "${valid[@]}" "${spoof[@]}" "$url$review"
assert_status 200 'valid POST with spoofed identity headers' "${valid[@]}" "${spoof[@]}" \
    -H 'Content-Type: application/json' --data '{"decision":"approve"}' "$url$pr"

python3 - "$tmp/requests.jsonl" "$review" "$pr" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as log:
    first, second, third = map(json.loads, log)
for request, method, path, body in (
    (first, "GET", sys.argv[2], ""),
    (second, "GET", sys.argv[2], ""),
    (third, "POST", sys.argv[3], '{"decision":"approve"}'),
):
    assert (request["method"], request["path"], request["body"]) == (method, path, body), request
    assert request["serials"] == ["ABCDEF"], request
    assert request["headers"]["host"] == "private-review", request
    assert set(request["headers"]) <= {
        "host", "x-review-certificate", "connection", "content-length", "content-type"
    }, request
assert third["headers"]["content-type"] == "application/json", third
print("PASS: upstream received exactly three requests, each with one verified serial and no caller identity")
PY
