#!/usr/bin/env bash
# Sourced by canary.sh rehearse; operate only on its newly generated project.
runtime_check="$CANARY_DIR/../../scripts/docker-review-rehearsal/check-runtime.sh"
for service in api worker ingress postgres; do
    echo "Checking effective runtime limits: $service"
    compose exec -T "$service" sh -es < "$runtime_check"
done
for service in api worker postgres; do
    compose exec -T "$service" awk 'NR > 1 && $2 == "00000000" {exit 1}' /proc/net/route
    compose exec -T "$service" awk '$1 ~ /^0+$/ && $2 == "00" && $10 != "lo" {exit 1}' /proc/net/ipv6_route
done
compose exec -T api sh -ec '
    test ! -e /candidate
    test ! -e /evidence/intake
    test "$(stat -c %a /evidence/published)" = 700
    awk '\''$5 == "/evidence/published" && $6 ~ /^ro(,|$)/ {ok=1} END {exit !ok}'\'' /proc/self/mountinfo
'
compose exec -T worker sh -ec '
    test -w /candidate/grants && test -w /candidate/staging
    test -w /evidence/intake && test -w /evidence/published
    test ! -e /state-disabled
    git --version
    tesseract --list-langs | grep -Fx eng
    { printf "P2\n100 100\n255\n"; yes 255 | head -n 10000; } >/tmp/blank.pgm
    text=$(LC_ALL=C OMP_THREAD_LIMIT=1 tesseract stdin stdout --tessdata-dir "$AUTOFACUM_EVIDENCE_TESSDATA" -l eng --dpi 96 --psm 11 </tmp/blank.pgm)
    test -z "$text"
    rm /tmp/blank.pgm
'
compose logs --no-color worker | grep -F 'autofactum worker ready' >/dev/null
# Fresh DB; no automation settings or review access is provisioned by this deployment.
psql_canary() { compose exec -T postgres psql -X -qAt -v ON_ERROR_STOP=1 -U canary -d canary "$@"; }
snapshot() {
    psql_canary -c "SELECT (SELECT count(*) FROM workflow_runs), (SELECT count(*) FROM approval_requests), (SELECT count(*) FROM candidate_evidence_publications), (SELECT count(*) FROM automation_settings), (SELECT count(*) FROM github_app_connections);"
}
test "$(snapshot)" = '0|0|0|0|0'

api_id=$(compose ps -q api)
for service in api worker postgres; do
    id=$(compose ps -q "$service")
    test "$(docker inspect --format '{{len .HostConfig.PortBindings}}' "$id")" = 0
done
test "$(docker inspect --format '{{len .HostConfig.PortBindings}}' "$(compose ps -q ingress)")" = 1
for ip in $(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$api_id"); do
    # On Linux a host can sometimes connect directly to an unpublished bridge IP.
    # These isolated networks must deny even that path, and deny the worker path.
    python3 - "$ip" <<'PY'
import socket, sys
try:
    with socket.create_connection((sys.argv[1], 3000), timeout=1):
        raise SystemExit("host can connect directly to the API")
except OSError:
    pass
PY
    if compose exec -T worker timeout 2 bash -c 'echo >/dev/tcp/"$1"/3000' _ "$ip" 2>/dev/null; then
        echo 'worker can reach approval API without ingress' >&2
        exit 1
    fi
done

code() {
    curl_review --path-as-is -o "$tls/response" -D "$tls/headers" -w '%{http_code}' "$@"
}
test "$(code "$url/v1/runs")" = 200
grep -qi '^Cache-Control: private, no-store' "$tls/headers"
for absent in absent rogue wrong-server; do
    args=()
    case "$absent" in
        absent) args=(--cacert "$tls/reviewer/ca.crt") ;;
        rogue) args=(--cacert "$tls/reviewer/ca.crt" --cert "$tls/reviewer/rogue.crt" --key "$tls/reviewer/rogue.key") ;;
        wrong-server) args=(--cacert "$tls/reviewer/rogue.crt" --cert "$tls/reviewer/reviewer.crt" --key "$tls/reviewer/reviewer.key") ;;
    esac
    status=$(curl -q --noproxy '*' --silent --max-time 5 -o /dev/null -w '%{http_code}' "${args[@]}" "$url/ready") || test "$status" = 000
    case "$status" in 000|400|403) ;; *) echo "TLS negative failed: $absent ($status)" >&2; exit 1 ;; esac
    if [[ $absent == wrong-server ]]; then test "$status" = 000; fi
done
run=00000000-0000-4000-8000-000000000087
digest=$(printf '%064d' 0)
for decision in approve reject; do
    payload="{\"decision\":\"$decision\",\"action_sha256\":\"$digest\",\"decided_by\":\"spoofed-admin\"}"
    for path in "/v1/runs/$run/approvals/implement" "/v1//runs/$run/approvals/implement" \
        "/v1/runs/$run/other/../approvals/implement" "/v1/runs/$run/%61pprovals/implement" \
        "/v1/runs/$run/approvals/implement?override=1" /v1/runs; do
        test "$(code -H 'Content-Type: application/json' -H 'X-Forwarded-User: spoofed-admin' --data "$payload" "$url$path")" = 405
    done
done
for path in "/v1/runs/$run/approvals/implement" "/v1/runs/$run/%61pprovals/implement" \
    /v1/approvals /v1/github/setup/callback /v1/github/setup/install /v1/automation/settings \
    /evidence/published /v1/runs?override=1 /; do
    test "$(code -H 'X-HTTP-Method-Override: POST' "$url$path")" = 404
done
for path in "/v1/runs/$run/review-evidence" "/v1/runs/$run/review-evidence/1/${digest:0:40}/review.png"; do
    test "$(code "$url$path")" = 404
    test ! -s "$tls/response"
    grep -qi '^Cache-Control: private, no-store' "$tls/headers"
done
test "$(snapshot)" = '0|0|0|0|0'
echo 'PASS: normal worker and migrations, least privilege, isolated API/DB, verified mTLS, no mutations, spoofed approve/reject denied, private evidence fail-closed'
