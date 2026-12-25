#!/usr/bin/env bash
# Sourced only by canary.sh rehearse-decisions against its fresh project.
runtime_check="$CANARY_DIR/../../scripts/docker-review-rehearsal/check-runtime.sh"
echo "Checking disposable runtime isolation"
for service in api ingress postgres; do
    compose exec -T "$service" sh -es < "$runtime_check"
done
running=$(compose ps --status running --services | sort)
test "$running" = $'api\ningress\npostgres'
test "$(docker inspect --format '{{len .HostConfig.PortBindings}}' "$(compose ps -q api)")" = 0
test "$(docker inspect --format '{{len .HostConfig.PortBindings}}' "$(compose ps -q postgres)")" = 0
compose exec -T api sh -ec '
    test -S /decision/review.sock
    test ! -e /candidate && test ! -e /evidence/published
    # Ignore namespace sockets owned by Docker, not by the API process.
    listeners=$(awk '\''$4 == "0A" {print $10}'\'' /proc/net/tcp /proc/net/tcp6)
    test -r /proc/1/fd && test -x /proc/1/fd
    for fd in /proc/1/fd/*; do
        target=$(readlink "$fd") || exit 1
        for inode in $listeners; do
            test "$target" != "socket:[$inode]" || exit 1
        done
    done
    awk '\''NR > 1 && $2 == "00000000" {exit 1}'\'' /proc/net/route
    awk '\''$1 ~ /^0+$/ && $2 == "00" && $10 != "lo" {exit 1}'\'' /proc/net/ipv6_route
'
compose exec -T ingress awk '$5 == "/decision" && $6 ~ /^ro(,|$)/ {ok=1} END {exit !ok}' /proc/self/mountinfo

echo "Checking synthetic decisions through HTTPS and PostgreSQL"
sql() { compose exec -T postgres psql -X -qAt -v ON_ERROR_STOP=1 -U canary -d canary -c "$1"; }
run_a=00000000-0000-4000-8000-000000000087
run_b=00000000-0000-4000-8000-000000000088
route_a="/v1/runs/$run_a/approvals/synthetic-review"
route_b="/v1/runs/$run_b/approvals/synthetic-review"
digest_a=$(printf '%s' 'canary-87 synthetic action A' | sha256sum | cut -d ' ' -f1)
digest_b=$(printf '%s' 'canary-87 synthetic action B' | sha256sum | cut -d ' ' -f1)
approval_a="{\"decision\":\"approve\",\"action_sha256\":\"$digest_a\"}"
rejection_b="{\"decision\":\"reject\",\"action_sha256\":\"$digest_b\"}"
rows() {
    sql "SELECT run_id, node_id, encode(action_sha256, 'hex'), status, decided_by, decided_at IS NOT NULL FROM approval_requests ORDER BY run_id"
}
external_counts() {
    sql 'SELECT (SELECT count(*) FROM external_work_items),
                (SELECT count(*) FROM provider_operations),
                (SELECT count(*) FROM automation_settings),
                (SELECT count(*) FROM github_app_connections),
                (SELECT count(*) FROM github_merge_executions),
                (SELECT count(*) FROM candidate_test_intakes),
                (SELECT count(*) FROM candidate_test_receipts),
                (SELECT count(*) FROM candidate_evidence_publications)'
}
codes() {
    local expected=$1; shift
    local actual
    actual=$(curl_review --path-as-is -o /dev/null -w '%{http_code}' "$@")
    if [[ $actual != "$expected" ]]; then
        echo "Expected HTTP $expected, got $actual on ${*: -1}" >&2
        return 1
    fi
}
post() {
    local expected=$1 path=$2 payload=$3; shift 3
    codes "$expected" -H 'Content-Type: application/json' --data "$payload" "$@" "$url$path"
}
test "$(rows)" = "$run_a|synthetic-review|$digest_a|pending||f
$run_b|synthetic-review|$digest_b|pending||f"
test "$(external_counts)" = '0|0|0|0|0|0|0|0'
for client in absent rogue ungranted; do
    args=()
    if [[ $client != absent ]]; then
        args=(--cert "$tls/reviewer/$client.crt" --key "$tls/reviewer/$client.key")
    fi
    status=$(curl -q --noproxy '*' --silent --max-time 5 -o /dev/null -w '%{http_code}' \
        --cacert "$tls/reviewer/ca.crt" "${args[@]}" -H 'Content-Type: application/json' \
        -H 'X-Canary-Principal: canary-reviewer' --data "$approval_a" "$url$route_a") || test "$status" = 000
    case "$client:$status" in
        absent:000|absent:400|rogue:000|rogue:400|ungranted:403) ;;
        *) echo "Unexpected TLS rejection result: $client ($status)" >&2; exit 1 ;;
    esac
done
for header in 'X-Canary-Principal: canary-reviewer' 'X-Canary-Principal: spoofed-admin' \
    'X-Forwarded-User: spoofed-admin' 'X-HTTP-Method-Override: GET'; do
    post 400 "$route_a" "$approval_a" -H "$header"
    post 400 "$route_b" "$rejection_b" -H "$header"
done
post 422 "$route_a" "${approval_a%\}},\"decided_by\":\"spoofed-admin\"}"
post 422 "$route_b" "${rejection_b%\}},\"decided_by\":\"spoofed-admin\"}"
for path in "/v1/runs/$run_a/approvals/other" \
    "/v1/runs/00000000-0000-4000-8000-000000000089/approvals/synthetic-review" \
    "/v1/runs/$run_a/%61pprovals/synthetic-review" "/v1//runs/$run_a/approvals/synthetic-review" \
    "/v1/runs/$run_a/other/../approvals/synthetic-review" "$route_a?override=1" "${route_a^^}" \
    /v1/runs /v1/github/setup/start /v1/automation/settings; do
    post 404 "$path" "$approval_a"
done
codes 404 "$url$route_a"
post 409 "$route_a" "${approval_a/$digest_a/$digest_b}"
post 409 "$route_b" "${rejection_b/$digest_b/$digest_a}"
test "$(rows)" = "$run_a|synthetic-review|$digest_a|pending||f
$run_b|synthetic-review|$digest_b|pending||f"
test "$(sql 'SELECT count(*) FROM run_events')" = 0

post 204 "$route_a" "$approval_a"
post 204 "$route_b" "$rejection_b"
post 409 "$route_a" "$approval_a"
post 409 "$route_b" "$rejection_b"
test "$(rows)" = "$run_a|synthetic-review|$digest_a|approved|canary-reviewer|t
$run_b|synthetic-review|$digest_b|rejected|canary-reviewer|t"
test "$(sql "SELECT kind, payload->>'decided_by', payload->>'node_id' FROM run_events WHERE kind LIKE 'approval.%' ORDER BY run_id, sequence")" = 'approval.approved|canary-reviewer|synthetic-review
approval.rejected|canary-reviewer|synthetic-review'
test "$(sql "SELECT r.status, n.status, n.attempt, n.output IS NULL FROM workflow_runs r JOIN node_executions n ON n.run_id = r.id ORDER BY r.id")" = 'running|running|1|t
failed|failed|0|t'
test "$(external_counts)" = '0|0|0|0|0|0|0|0'
echo 'PASS: mTLS synthetic decision scope, spoofing and stale/replayed digest rejected, exact persisted actor and decisions verified, no worker or publication'
